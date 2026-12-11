// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The argv fast path for the commands an agent's hooks and status line run
//! (`specs/Auto-Daemonization.md` § "Work that runs once per host", R5;
//! RA-M2 of the Single-Instance Work plan).
//!
//! Claude Code runs its status line on every update (at most once per
//! 300 ms) and a hook at every turn edge and sub-agent, each a new `ah`
//! process. These commands only forward a small message to the recorder that
//! owns the session, over its IPC socket, and need nothing but their stdin,
//! their environment and that socket:
//!
//! - `ah agent status-line` ([`crate::agent::status_line`]);
//! - `ah agent fs snapshot [--recorder-socket S] --activity awaiting-input|resumed`
//!   and `… --subagent started|stopped` ([`crate::agent::fs`]);
//! - `ah agent turn-boundary started|ended [--ack json]`
//!   ([`crate::agent::turn_boundary`]);
//! - `ah agent-hook run --session S --digest D <hook-id>`, the Shared Agent
//!   Configuration hook shim ([`crate::agent_hook`]), which answers with its
//!   own exit status and must keep its standard error to its answer.
//!
//! A full start costs each of them the command-line grammar, the
//! configuration (resolved and schema-checked), logging, the crash-recovery
//! lease sweep and a Tokio worker per CPU: about 60 ms of CPU, many times
//! what the command itself does. So `main` asks [`run_if_requested`] first,
//! right after the process-start duties that must precede any thread, and an
//! argv of exactly one of these shapes runs on a current-thread runtime with
//! none of the rest. Each runs the very function the full path runs, so its
//! behaviour, including "always exit 0, never block" and the status line's
//! Windows quoting (done by the launcher, in the installed command), is
//! unchanged.
//!
//! The match is strict: any other argument, a repeated option or a value the
//! command would not accept, sends the argv down the ordinary path, which
//! parses and reports it as before. What the fast path gives up is logging:
//! these commands log only at `debug`, which the default level drops anyway.
//! `AH_HOOK_FAST_PATH=0` (or `off`, `false`) turns the fast path off, for
//! someone who wants those lines in the log file or suspects the fast path.

use std::ffi::OsString;

use crate::agent::turn_boundary::{AgentTurnBoundaryArgs, TurnBoundaryAck, TurnBoundaryEdge};

/// The environment variable that turns the fast path off.
pub const FAST_PATH_ENV: &str = "AH_HOOK_FAST_PATH";

/// A command the fast path runs, parsed from its argv.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FastCommand {
    /// `ah agent status-line`.
    StatusLine,
    /// `ah agent turn-boundary <edge> [--ack json]`.
    TurnBoundary {
        edge: TurnBoundaryEdge,
        ack: Option<TurnBoundaryAck>,
    },
    /// `ah agent fs snapshot [--recorder-socket S] --activity <edge>`.
    Activity {
        awaiting_input: bool,
        recorder_socket: Option<String>,
    },
    /// `ah agent fs snapshot [--recorder-socket S] --subagent <edge>`.
    Subagent {
        started: bool,
        recorder_socket: Option<String>,
    },
    /// `ah agent-hook run --session S --digest D <hook-id>`.
    AgentHookRun {
        session: String,
        digest: String,
        hook_id: String,
    },
}

/// The fast-path command `arguments` (the whole argv, program name first)
/// name, or `None` for anything else, which the ordinary path handles.
#[must_use]
pub fn parse(arguments: &[OsString]) -> Option<FastCommand> {
    let words: Vec<&str> =
        arguments.iter().skip(1).map(|word| word.to_str()).collect::<Option<_>>()?;
    match words.as_slice() {
        ["agent", "status-line"] => Some(FastCommand::StatusLine),
        ["agent", "turn-boundary", rest @ ..] => parse_turn_boundary(rest),
        ["agent", "fs", "snapshot", rest @ ..] => parse_snapshot_hook(rest),
        ["agent-hook", "run", rest @ ..] => parse_agent_hook_run(rest),
        _ => None,
    }
}

/// `--session S --digest D <hook-id>`, the options in any order, each once;
/// a hook id that looks like an option goes to the full path.
fn parse_agent_hook_run(words: &[&str]) -> Option<FastCommand> {
    let mut session = None;
    let mut digest = None;
    let mut hook_id = None;
    let mut options = Options::new(words);
    while let Some(word) = options.next_word() {
        let slot = if let Some(value) = options.value_of("--session", word)? {
            (&mut session, value)
        } else if let Some(value) = options.value_of("--digest", word)? {
            (&mut digest, value)
        } else if word.starts_with('-') {
            return None;
        } else {
            (&mut hook_id, word)
        };
        if slot.0.replace(slot.1).is_some() {
            return None;
        }
    }
    Some(FastCommand::AgentHookRun {
        session: session.filter(|value| !value.is_empty())?.to_string(),
        digest: digest?.to_string(),
        hook_id: hook_id?.to_string(),
    })
}

/// `<edge> [--ack json]`, in either order, the option at most once, as
/// `--ack json` or `--ack=json`.
fn parse_turn_boundary(words: &[&str]) -> Option<FastCommand> {
    let mut edge = None;
    let mut ack = None;
    let mut options = Options::new(words);
    while let Some(word) = options.next_word() {
        if let Some(value) = options.value_of("--ack", word)? {
            if ack.replace(value).is_some() {
                return None;
            }
            continue;
        }
        let parsed = match word {
            "started" => TurnBoundaryEdge::Started,
            "ended" => TurnBoundaryEdge::Ended,
            _ => return None,
        };
        if edge.replace(parsed).is_some() {
            return None;
        }
    }
    let ack = match ack {
        None => None,
        Some("json") => Some(TurnBoundaryAck::Json),
        Some(_) => return None,
    };
    Some(FastCommand::TurnBoundary { edge: edge?, ack })
}

/// The `fs snapshot` hook options: `--recorder-socket`, and exactly one of
/// `--activity` and `--subagent` (the full path would let `--activity` win
/// over `--subagent`; that combination is left to it).
fn parse_snapshot_hook(words: &[&str]) -> Option<FastCommand> {
    let mut socket = None;
    let mut activity = None;
    let mut subagent = None;
    let mut options = Options::new(words);
    while let Some(word) = options.next_word() {
        let slot = if let Some(value) = options.value_of("--recorder-socket", word)? {
            (&mut socket, value)
        } else if let Some(value) = options.value_of("--activity", word)? {
            (&mut activity, value)
        } else if let Some(value) = options.value_of("--subagent", word)? {
            (&mut subagent, value)
        } else {
            return None;
        };
        if slot.0.replace(slot.1).is_some() {
            return None;
        }
    }
    // An empty socket path is not one the full path would treat as absent
    // (it would fail to connect); leave it to the full path.
    if socket.is_some_and(str::is_empty) {
        return None;
    }
    let recorder_socket = socket.map(str::to_string);
    match (activity, subagent) {
        (Some(edge), None) => Some(FastCommand::Activity {
            awaiting_input: match edge {
                "awaiting-input" => true,
                "resumed" => false,
                _ => return None,
            },
            recorder_socket,
        }),
        (None, Some(edge)) => Some(FastCommand::Subagent {
            started: match edge {
                "started" => true,
                "stopped" => false,
                _ => return None,
            },
            recorder_socket,
        }),
        _ => None,
    }
}

/// A cursor over option words, reading `--name value` and `--name=value`.
struct Options<'a> {
    words: &'a [&'a str],
    at: usize,
}

impl<'a> Options<'a> {
    fn new(words: &'a [&'a str]) -> Self {
        Self { words, at: 0 }
    }

    fn next_word(&mut self) -> Option<&'a str> {
        let word = self.words.get(self.at).copied()?;
        self.at += 1;
        Some(word)
    }

    /// `Some(Some(value))` when `word` is option `name` (its value taken
    /// from the word or the next one), `Some(None)` when it is not, `None`
    /// when it is but has no value or its value looks like an option.
    #[allow(clippy::option_option)]
    fn value_of(&mut self, name: &str, word: &'a str) -> Option<Option<&'a str>> {
        if let Some(value) = word.strip_prefix(name).and_then(|rest| rest.strip_prefix('=')) {
            return Some(Some(value));
        }
        if word != name {
            return Some(None);
        }
        let value = self.next_word()?;
        if value.starts_with("--") {
            return None;
        }
        Some(Some(value))
    }
}

/// Whether the environment turned the fast path off.
fn disabled(value: Option<&str>) -> bool {
    value.is_some_and(|value| {
        matches!(
            value.trim().to_ascii_lowercase().as_str(),
            "0" | "off" | "false" | "no"
        )
    })
}

/// Run the fast-path command `arguments` name and return its exit status,
/// or `None` (having done nothing) when they name none, or the fast path is
/// off. Called by `main` before the runtime, the command-line grammar, the
/// configuration and the lease sweep.
#[must_use]
pub fn run_if_requested(arguments: &[OsString]) -> Option<i32> {
    if disabled(std::env::var(FAST_PATH_ENV).ok().as_deref()) {
        return None;
    }
    let command = parse(arguments)?;
    // The hook shim is synchronous and answers with its own exit status.
    if let FastCommand::AgentHookRun {
        session,
        digest,
        hook_id,
    } = &command
    {
        return Some(crate::agent_hook::run_shim(
            std::path::Path::new(session),
            digest,
            hook_id,
        ));
    }
    // On the entrypoint thread's stack, like every other `ah` command: the
    // futures are small, but a Windows main thread has only 1 MiB.
    let outcome = ah_core::async_entrypoint::run_on_entrypoint_stack("ah-hook", move || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|error| anyhow::anyhow!("build the ah hook runtime: {error}"))?;
        runtime.block_on(run(command))
    });
    let result = outcome.map_err(|error| anyhow::anyhow!("spawn the ah hook thread: {error}"));
    Some(match result.and_then(|result| result) {
        Ok(()) => 0,
        Err(error) => {
            // What `main` returning this error would print, and its status.
            use std::io::Write as _;
            let _ = writeln!(std::io::stderr(), "Error: {error:?}");
            1
        }
    })
}

/// Run `command` exactly as the full path's dispatch would.
async fn run(command: FastCommand) -> anyhow::Result<()> {
    match command {
        FastCommand::StatusLine => {
            crate::agent::status_line::AgentStatusLineArgs::default().run().await
        }
        FastCommand::TurnBoundary { edge, ack } => AgentTurnBoundaryArgs { edge, ack }.run().await,
        FastCommand::Activity {
            awaiting_input,
            recorder_socket,
        } => crate::agent::fs::report_activity(awaiting_input, recorder_socket.as_deref()).await,
        FastCommand::Subagent {
            started,
            recorder_socket,
        } => crate::agent::fs::report_subagent(started, recorder_socket.as_deref()).await,
        FastCommand::AgentHookRun {
            session,
            digest,
            hook_id,
        } => {
            // Answered before the runtime by `run_if_requested`; kept total.
            std::process::exit(crate::agent_hook::run_shim(
                std::path::Path::new(&session),
                &digest,
                &hook_id,
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser as _;

    fn argv(line: &str) -> Vec<OsString> {
        std::iter::once("ah")
            .chain(line.split_whitespace())
            .map(OsString::from)
            .collect()
    }

    /// The command lines the launchers install (`agent/start.rs`,
    /// `ah_agents::claude::snapshot_hook_settings`, the turn-boundary hooks of
    /// the other agents) take the fast path, in each spelling clap accepts.
    #[test]
    fn the_installed_hook_command_lines_take_the_fast_path() {
        assert_eq!(
            parse(&argv("agent status-line")),
            Some(FastCommand::StatusLine)
        );
        assert_eq!(
            parse(&argv("agent turn-boundary started")),
            Some(FastCommand::TurnBoundary {
                edge: TurnBoundaryEdge::Started,
                ack: None
            })
        );
        for line in [
            "agent turn-boundary ended --ack json",
            "agent turn-boundary ended --ack=json",
            "agent turn-boundary --ack json ended",
        ] {
            assert_eq!(
                parse(&argv(line)),
                Some(FastCommand::TurnBoundary {
                    edge: TurnBoundaryEdge::Ended,
                    ack: Some(TurnBoundaryAck::Json)
                }),
                "{line}"
            );
        }
        assert_eq!(
            parse(&argv(
                "agent fs snapshot --recorder-socket /run/r.sock --activity awaiting-input"
            )),
            Some(FastCommand::Activity {
                awaiting_input: true,
                recorder_socket: Some("/run/r.sock".into())
            })
        );
        assert_eq!(
            parse(&argv("agent fs snapshot --activity=resumed")),
            Some(FastCommand::Activity {
                awaiting_input: false,
                recorder_socket: None
            })
        );
        assert_eq!(
            parse(&argv(
                "agent fs snapshot --subagent stopped --recorder-socket=/r.sock"
            )),
            Some(FastCommand::Subagent {
                started: false,
                recorder_socket: Some("/r.sock".into())
            })
        );
    }

    /// Everything else goes down the ordinary path: snapshots proper, other
    /// options, repeats, values the command refuses, help, global flags.
    #[test]
    fn anything_else_takes_the_ordinary_path() {
        for line in [
            "",
            "agent",
            "agent status-line --help",
            "agent status-line extra",
            "--log-level debug agent status-line",
            "agent turn-boundary",
            "agent turn-boundary sideways",
            "agent turn-boundary started ended",
            "agent turn-boundary started --ack xml",
            "agent turn-boundary started --ack",
            "agent turn-boundary started --ack json --ack json",
            "agent fs snapshot",
            "agent fs snapshot --label x",
            "agent fs snapshot --fs-snapshots zfs",
            "agent fs snapshot --activity awaiting-input --label x",
            "agent fs snapshot --activity sideways",
            "agent fs snapshot --activity resumed --subagent started",
            "agent fs snapshot --activity resumed --activity resumed",
            "agent fs snapshot --recorder-socket --activity resumed",
            "agent fs snapshot --recorder-socket= --activity resumed",
            "agent fs snapshot --subagent started payload",
            "agent fs snapshots --activity resumed",
        ] {
            assert_eq!(parse(&argv(line)), None, "{line:?}");
        }
    }

    /// Every argv the fast path takes is one the full grammar accepts as the
    /// same command, so the two paths can never disagree about what was
    /// asked. On the entrypoint stack, as `main` parses: the whole `Cli`
    /// grammar overflows a test thread's default stack.
    #[test]
    fn every_fast_path_argv_is_the_same_command_to_the_full_grammar() {
        ah_core::async_entrypoint::run_on_entrypoint_stack(
            "grammar",
            fast_path_argvs_match_the_full_grammar,
        )
        .expect("spawn the entrypoint thread");
    }

    fn fast_path_argvs_match_the_full_grammar() {
        use crate::{AgentCommands, Cli, Commands};
        for line in [
            "agent status-line",
            "agent turn-boundary ended --ack=json",
            "agent turn-boundary --ack json started",
            "agent fs snapshot --recorder-socket /r.sock --activity awaiting-input",
            "agent fs snapshot --subagent=started",
        ] {
            let fast = parse(&argv(line)).expect(line);
            let cli = Cli::try_parse_from(argv(line)).expect(line);
            let Some(Commands::Agent { subcommand }) = cli.command else {
                panic!("{line}: not an agent command");
            };
            match (*subcommand, fast) {
                (AgentCommands::StatusLine(_), FastCommand::StatusLine) => {}
                (AgentCommands::TurnBoundary(full), FastCommand::TurnBoundary { edge, ack }) => {
                    assert_eq!((full.edge, full.ack), (edge, ack), "{line}");
                }
                (
                    AgentCommands::Fs { .. },
                    FastCommand::Activity { .. } | FastCommand::Subagent { .. },
                ) => {}
                (_, fast) => panic!("{line}: the grammar disagrees with {fast:?}"),
            }
        }
    }

    /// The shim command line the hook registrations install
    /// (`ah_agents::agent_config::hooks::registration::shim_argv`) takes the
    /// fast path, means the same command to the full grammar, and anything
    /// malformed takes the ordinary path.
    #[test]
    fn the_agent_hook_shim_takes_the_fast_path() {
        let expected = FastCommand::AgentHookRun {
            session: "/s/hooks/session.json".into(),
            digest: "sha256:ab".into(),
            hook_id: "guard".into(),
        };
        for line in [
            "agent-hook run --session /s/hooks/session.json --digest sha256:ab guard",
            "agent-hook run guard --digest=sha256:ab --session=/s/hooks/session.json",
        ] {
            assert_eq!(parse(&argv(line)), Some(expected.clone()), "{line}");
        }
        for line in [
            "agent-hook run --session /s --digest d",
            "agent-hook run --digest d guard",
            "agent-hook run --session /s guard",
            "agent-hook run --session /s --digest d a b",
            "agent-hook run --session /s --digest d --help guard",
            "agent-hook run --session= --digest d guard",
            "agent-hook --session /s --digest d guard",
        ] {
            assert_eq!(parse(&argv(line)), None, "{line:?}");
        }
        ah_core::async_entrypoint::run_on_entrypoint_stack("grammar", || {
            use crate::{Cli, Commands};
            let line = "agent-hook run --session /s/hooks/session.json --digest sha256:ab guard";
            let cli = Cli::try_parse_from(argv(line)).expect(line);
            let Some(Commands::AgentHook(args)) = cli.command else {
                panic!("{line}: not the agent-hook command");
            };
            let crate::agent_hook::AgentHookCommand::Run(run) = args.command;
            assert_eq!(
                run.session,
                std::path::PathBuf::from("/s/hooks/session.json")
            );
            assert_eq!(run.digest, "sha256:ab");
            assert_eq!(run.hook_id, "guard");
        })
        .expect("spawn the entrypoint thread");
    }

    #[test]
    fn the_environment_can_turn_the_fast_path_off() {
        for value in ["0", "off", "FALSE", " no "] {
            assert!(disabled(Some(value)), "{value}");
        }
        for value in [None, Some(""), Some("1"), Some("on")] {
            assert!(!disabled(value), "{value:?}");
        }
    }
}
