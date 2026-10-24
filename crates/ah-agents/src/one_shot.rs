// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! One-shot launches: recognising them, and the output watch that keeps one
//! from waiting forever on a login nobody can complete.
//!
//! A one-shot launch takes one prompt, prints one answer and exits, with
//! nobody at the agent's terminal: `codex exec`, `opencode run`, `claude -p`,
//! `agy -p`, `amp -x`, `grok -p`, or any launch with `--non-interactive`. The
//! dotfiles `ai --ah-lite <agent> -p …` wrapper launches agents this way, and
//! its first fleet matrix found three ways such a launch fails slowly instead
//! of fast: a launch sent a test key to the real provider, and two agents
//! stopped at a browser login until the caller's timeout. The rules are in
//! `specs/CLI/direct-launchers.md` § "One-shot launches fail fast"; this module
//! is the one place that knows, per agent, what makes a launch one-shot and
//! what its login prompt looks like. The launcher's pre-launch checks
//! (`ah agent start`) and the recorder's output watch (`ah-tui`) both ask it.

use std::time::{Duration, Instant};

use ah_domain_types::AgentSoftware;

use crate::passthrough_args::{OptionSpelling, contains_option};

/// How long a one-shot launch may print nothing before the recorder reports
/// it once (`specs/CLI/direct-launchers.md` § "One-shot launches fail fast").
///
/// Only a diagnostic: Agent Harbor keeps the agent running, because a long
/// silent turn is legitimate and stopping it would need a new setting, which
/// the launcher does not have. Two minutes is well past an ordinary one-word
/// answer (seconds) and short of the 300 s timeout the fleet matrix used.
pub const NO_OUTPUT_DIAGNOSTIC_AFTER: Duration = Duration::from_secs(120);

/// The arguments after `--` that put each agent CLI into its one-shot mode.
struct OneShotArgs {
    agent: AgentSoftware,
    /// Subcommand words; any one of them in the option region (before an
    /// inner `--`) makes the launch one-shot.
    subcommands: &'static [&'static str],
    /// Options; any spelling of any one of them makes the launch one-shot.
    options: &'static [OptionSpelling],
}

/// Per agent, as each CLI documents it (checked against the installed CLIs,
/// 2026-10-24): `codex exec` (alias `e`, codex 0.162), `opencode run`
/// (1.19.0), `claude -p/--print`, `grok -p/--single`, `agy -p/--print` with
/// its `--prompt` alias (1.3.5; `--prompt-interactive` is the interactive
/// one), and `amp -x/--execute`.
const ONE_SHOT_ARGS: &[OneShotArgs] = &[
    OneShotArgs {
        agent: AgentSoftware::Codex,
        subcommands: &["exec", "e"],
        options: &[],
    },
    OneShotArgs {
        agent: AgentSoftware::Opencode,
        subcommands: &["run"],
        options: &[],
    },
    OneShotArgs {
        agent: AgentSoftware::Claude,
        subcommands: &[],
        options: &[OptionSpelling {
            long: "print",
            short: Some('p'),
        }],
    },
    OneShotArgs {
        agent: AgentSoftware::Grok,
        subcommands: &[],
        options: &[OptionSpelling {
            long: "single",
            short: Some('p'),
        }],
    },
    OneShotArgs {
        agent: AgentSoftware::AntiGravity,
        subcommands: &[],
        options: &[
            OptionSpelling {
                long: "print",
                short: Some('p'),
            },
            OptionSpelling {
                long: "prompt",
                short: None,
            },
        ],
    },
    OneShotArgs {
        agent: AgentSoftware::Amp,
        subcommands: &[],
        options: &[OptionSpelling {
            long: "execute",
            short: Some('x'),
        }],
    },
];

/// Whether the arguments after `--` put `agent` into its one-shot mode.
///
/// Recognition does not know which of the agent's options take values, so a
/// subcommand word is found anywhere before an inner `--`. That errs toward
/// "one-shot", which only adds the checks a one-shot launch gets; it never
/// removes anything from the launch.
pub fn passthrough_runs_one_shot(agent: AgentSoftware, args: &[String]) -> bool {
    let Some(rule) = ONE_SHOT_ARGS.iter().find(|rule| rule.agent == agent) else {
        return false;
    };
    let region_end = args.iter().position(|arg| arg == "--").unwrap_or(args.len());
    args[..region_end].iter().any(|arg| rule.subcommands.contains(&arg.as_str()))
        || rule.options.iter().any(|option| contains_option(args, option))
}

/// Whether a launch of `agent` is one-shot: `--non-interactive`, or arguments
/// after `--` that select the agent's one-shot mode.
///
/// A stdin that is not a terminal is deliberately not a signal: a wrapper
/// commonly gives `ah` a pseudo-terminal, and an interactive launch may be fed
/// from a pipe (`specs/Credentials-Management.md` § "Stored accounts with the
/// host HOME").
pub fn is_one_shot_launch(agent: AgentSoftware, non_interactive: bool, args: &[String]) -> bool {
    non_interactive || passthrough_runs_one_shot(agent, args)
}

/// What an agent prints when it has no login and starts an interactive one.
struct LoginPrompt {
    agent: AgentSoftware,
    /// Any one of these, in the agent's output with terminal escapes removed.
    needles: &'static [&'static str],
    /// How to log in, for the refusal message.
    remedy: &'static str,
}

/// The login prompts the output watch recognises.
///
/// - agy: measured on agy 1.3.5 with an empty HOME and no keyring (stderr):
///   "Authentication required. Please visit the URL to log in:". The fleet
///   matrix saw a newer agy print "Please visit the following URL to
///   authorize", which is kept as reported (not reproduced here).
/// - amp: measured on amp 0.0.1792022479 with an empty HOME (stdout): "No API
///   key found. Starting login flow...", then the device URL
///   `https://ampcode.com/auth/cli/device?user_code=…`. The
///   `/user_management/authorize/device` path is the one the device-code flow
///   is documented under, kept for builds that print it.
const LOGIN_PROMPTS: &[LoginPrompt] = &[
    LoginPrompt {
        agent: AgentSoftware::AntiGravity,
        needles: &[
            "Please visit the following URL to authorize",
            "Please visit the URL to log in",
        ],
        remedy: "run `agy` once on this host and complete its browser sign-in",
    },
    LoginPrompt {
        agent: AgentSoftware::Amp,
        needles: &[
            "No API key found. Starting login flow",
            "ampcode.com/auth/cli/device",
            "/user_management/authorize/device",
        ],
        remedy: "run `amp login` on this host, or export AMP_API_KEY (an Amp access token)",
    },
];

/// The message a one-shot launch that reached `agent`'s login prompt fails
/// with, or `None` for an agent whose login prompt is not recognised.
pub fn no_login_message(agent: AgentSoftware) -> Option<String> {
    LOGIN_PROMPTS.iter().find(|prompt| prompt.agent == agent).map(|prompt| {
        format!(
            "ah: {} has no login on this host; {}",
            agent.cli_arg(),
            prompt.remedy
        )
    })
}

/// The longest tail of output kept for matching a prompt that arrives split
/// across reads. Every needle is far shorter.
const TAIL_BYTES: usize = 4096;

/// Watches a one-shot launch's terminal output.
///
/// Fed every chunk the agent prints, it reports the agent's login prompt once
/// ([`Self::observe`]) and a long silence once ([`Self::silence`]). It holds
/// no process handle: stopping the agent is the caller's (the recorder's).
#[derive(Debug, Clone)]
pub struct OneShotOutputWatch {
    agent: AgentSoftware,
    tail: String,
    last_output: Instant,
    no_output_after: Duration,
    login_reported: bool,
    silence_reported: bool,
}

impl OneShotOutputWatch {
    /// A watch over a one-shot launch of `agent` that started at `now`.
    pub fn new(agent: AgentSoftware, now: Instant) -> Self {
        Self {
            agent,
            tail: String::new(),
            last_output: now,
            no_output_after: NO_OUTPUT_DIAGNOSTIC_AFTER,
            login_reported: false,
            silence_reported: false,
        }
    }

    /// The same watch with another silence threshold (tests).
    pub fn with_no_output_after(mut self, threshold: Duration) -> Self {
        self.no_output_after = threshold;
        self
    }

    /// Feed one chunk of output read at `now`. Returns the refusal message the
    /// first time the agent's login prompt appears, and `None` otherwise.
    pub fn observe(&mut self, chunk: &[u8], now: Instant) -> Option<String> {
        let text = String::from_utf8_lossy(chunk);
        let visible = crate::output_matchers::strip_ansi_codes(&text);
        if !visible.trim().is_empty() {
            self.last_output = now;
        }
        if self.login_reported {
            return None;
        }
        let prompt = LOGIN_PROMPTS.iter().find(|prompt| prompt.agent == self.agent)?;
        self.tail.push_str(&visible);
        if self.tail.len() > TAIL_BYTES {
            let mut cut = self.tail.len() - TAIL_BYTES;
            while !self.tail.is_char_boundary(cut) {
                cut += 1;
            }
            self.tail.drain(..cut);
        }
        if prompt.needles.iter().any(|needle| self.tail.contains(needle)) {
            self.login_reported = true;
            return no_login_message(self.agent);
        }
        None
    }

    /// The silence diagnostic, once, when nothing visible has been printed for
    /// the threshold by `now`.
    pub fn silence(&mut self, now: Instant) -> Option<String> {
        if self.silence_reported || now.duration_since(self.last_output) < self.no_output_after {
            return None;
        }
        self.silence_reported = true;
        Some(format!(
            "ah: {} has printed nothing for {} s in a one-shot launch; it may be waiting on \
             the network, a login or input it cannot get. Agent Harbor keeps it running; stop \
             it with Ctrl-C or a signal to `ah`.",
            self.agent.cli_arg(),
            self.no_output_after.as_secs()
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|arg| (*arg).to_string()).collect()
    }

    /// The `ai --ah-lite` wrapper's one-shot arguments are one-shot for every
    /// agent; the same agents' interactive arguments are not.
    #[test]
    fn one_shot_passthrough_is_recognised_per_agent() {
        let one_shot = [
            (
                AgentSoftware::Codex,
                &[
                    "--dangerously-bypass-approvals-and-sandbox",
                    "--search",
                    "exec",
                    "hi",
                ][..],
            ),
            (AgentSoftware::Codex, &["e", "hi"][..]),
            (AgentSoftware::Opencode, &["run", "hi"][..]),
            (
                AgentSoftware::Claude,
                &["--dangerously-skip-permissions", "-p", "hi"][..],
            ),
            (AgentSoftware::Claude, &["--print", "hi"][..]),
            (AgentSoftware::Grok, &["-p", "hi"][..]),
            (
                AgentSoftware::AntiGravity,
                &["--dangerously-skip-permissions", "-p", "hi"][..],
            ),
            (AgentSoftware::AntiGravity, &["--prompt=hi"][..]),
            (AgentSoftware::Amp, &["-x", "hi"][..]),
            (AgentSoftware::Amp, &["--execute", "hi"][..]),
        ];
        for (agent, list) in one_shot {
            assert!(
                passthrough_runs_one_shot(agent, &args(list)),
                "{agent:?} {list:?} is one-shot"
            );
        }
        let interactive = [
            (AgentSoftware::Codex, &["--search"][..]),
            (AgentSoftware::Codex, &["--", "exec"][..]),
            (AgentSoftware::Opencode, &["--model", "x/y"][..]),
            (
                AgentSoftware::Claude,
                &["--dangerously-skip-permissions"][..],
            ),
            (
                AgentSoftware::AntiGravity,
                &["--prompt-interactive", "hi"][..],
            ),
            (AgentSoftware::Amp, &[][..]),
            // `run` is OpenCode's subcommand, not Codex's.
            (AgentSoftware::Codex, &["run"][..]),
        ];
        for (agent, list) in interactive {
            assert!(
                !passthrough_runs_one_shot(agent, &args(list)),
                "{agent:?} {list:?} is not one-shot"
            );
        }
        assert!(is_one_shot_launch(AgentSoftware::Claude, true, &[]));
        assert!(!is_one_shot_launch(AgentSoftware::Claude, false, &[]));
    }

    /// The agy and amp prompts are recognised, also when split across reads
    /// and wrapped in terminal escapes; ordinary output is not; the refusal is
    /// reported once.
    #[test]
    fn output_watch_reports_a_login_prompt_once() {
        let now = Instant::now();
        let mut agy = OneShotOutputWatch::new(AgentSoftware::AntiGravity, now);
        assert_eq!(agy.observe(b"hi\n", now), None);
        assert_eq!(agy.observe(b"\x1b[1mPlease visit the follo", now), None);
        let message = agy
            .observe(
                b"wing URL to authorize:\x1b[0m https://accounts.google.com/x\n",
                now,
            )
            .expect("agy's login prompt is recognised across reads");
        assert!(
            message.starts_with("ah: agy has no login on this host; run `agy`"),
            "{message}"
        );
        assert_eq!(agy.observe(b"Please visit the URL to log in", now), None);

        let mut agy_135 = OneShotOutputWatch::new(AgentSoftware::AntiGravity, now);
        assert!(
            agy_135
                .observe(
                    b"Authentication required. Please visit the URL to log in:\n",
                    now
                )
                .is_some()
        );

        let mut amp = OneShotOutputWatch::new(AgentSoftware::Amp, now);
        let message = amp
            .observe(
                b"To log in, visit:\n\nhttps://ampcode.com/auth/cli/device?user_code=ABCD-EFGH\n",
                now,
            )
            .expect("amp's device-code URL is recognised");
        assert!(
            message.contains("amp has no login on this host; run `amp login`"),
            "{message}"
        );

        // Another agent's watch ignores agy's text: the prompts are per agent.
        let mut claude = OneShotOutputWatch::new(AgentSoftware::Claude, now);
        assert_eq!(
            claude.observe(b"Please visit the following URL to authorize", now),
            None
        );
    }

    /// Silence is reported once, after the threshold, and visible output
    /// restarts the clock; escapes alone do not.
    #[test]
    fn output_watch_reports_a_long_silence_once() {
        let start = Instant::now();
        let threshold = Duration::from_secs(10);
        let mut watch =
            OneShotOutputWatch::new(AgentSoftware::Opencode, start).with_no_output_after(threshold);
        assert_eq!(watch.silence(start + Duration::from_secs(9)), None);
        assert_eq!(
            watch.observe(b"partial", start + Duration::from_secs(9)),
            None
        );
        assert_eq!(watch.silence(start + Duration::from_secs(18)), None);
        assert_eq!(
            watch.observe(b"\x1b[?25l", start + Duration::from_secs(18)),
            None
        );
        let diagnostic = watch
            .silence(start + Duration::from_secs(19))
            .expect("ten silent seconds are reported");
        assert!(
            diagnostic.starts_with("ah: opencode has printed nothing for 10 s"),
            "{diagnostic}"
        );
        assert_eq!(watch.silence(start + Duration::from_secs(60)), None);
    }
}
