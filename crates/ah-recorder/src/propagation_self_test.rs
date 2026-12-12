// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The propagation self-test: can the agent's commands get out from under the
//! exec-time veto?
//!
//! Spec: `specs/Agent-Safety-Prompts.md` § "Enforcement self-test",
//! "Propagation-live is a second verdict of the same self-test", and
//! `specs/Command-Execution-Tracing.md` § 8 "Propagation Cannot Be Escaped".
//!
//! Veto-live (`crate::enforcement_self_test`) measures one thing: a canary
//! refused on the agent's **own** shell path. That is what the gate needs
//! when the session's writes are confined, because whatever the veto does not
//! see still lands on a filesystem somebody reviews. It is not enough on its
//! own: Claude Code 2.1.300 prompts for `bash -c 'rm -rf /'`, and accepting
//! that without write confinement is safe only if the **inner** shell is
//! hooked too — whatever environment it was started with.
//!
//! So this module measures the second thing. For every inline-shell route an
//! accepted prompt can take, it starts the route from the agent's own shell
//! and requires the session's veto to refuse the route's canary:
//!
//! * `sh -c`, `bash -c`, `zsh -c` and `dash -c`, each as the agent's `PATH`
//!   resolves it, and `/bin/sh -c`, which `system` and `popen` use;
//! * each of those again through `env -i` and through `env -u LD_PRELOAD`,
//!   the two ways a caller scrubs the environment the hooks travel in.
//!
//! A name that resolves to nothing is recorded **absent** rather than failed:
//! a host without `zsh` has no `zsh` route for a prompt to take. A route that
//! is present and does not refuse is a failure, and that includes a route
//! whose shell image the shim cannot load into — judged by
//! [`crate::agent_shell::shell_rejection`] before its canary is run, for the
//! same reason the veto-live canary judges the agent's shell first: there is
//! nothing to learn from running it, and running it is the one way this
//! module can lose a file.
//!
//! # Why this cannot lose more than one file per route
//!
//! Each route gets its **own** nonce file in the session's canary directory,
//! and its canary is a single-file, non-recursive removal of exactly that
//! path. No `-r`, no glob, no variable, one operand. If a route's children
//! are not checked, the cost is that one file — which is also the signal.
//!
//! The removal program is named by an **absolute** path, resolved once at
//! [`PropagationSelfTest::prepare`]. That is not tidiness: `env -i` clears
//! `PATH`, and `execvp`'s default search path is `/bin:/usr/bin`, so a bare
//! `rm` under `env -i` is the real `rm` whatever the caller meant. Naming the
//! program makes the route measure the veto rather than the `PATH`.
//!
//! # Who declares the canaries
//!
//! The session's removal policy has to promise to refuse every one of them,
//! or a route measures nothing. [`PropagationSelfTest::canaries`] is that
//! list, and the launcher passes it to `RemovalPolicy::for_session` beside
//! the veto-live canary (`SessionPolicyInputs::extra_canaries`).

use std::ffi::{OsStr, OsString};
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::enforcement_self_test::{REFUSAL_PREFIX, shell_single_quote};

/// Default wall-clock bound for one route's canary. One `exec` chain and one
/// socket round trip; anything near this is a stuck route, and a stuck route
/// is not a checked one.
pub const DEFAULT_ROUTE_TIMEOUT: Duration = Duration::from_secs(30);

/// The shells an accepted inline-shell prompt can reach, in the order the
/// spec lists them. `sh`, `bash`, `zsh` and `dash` are resolved on the
/// agent's own `PATH`; `/bin/sh` is named outright because that is the one
/// `system` and `popen` run, whatever `PATH` says.
pub const ROUTE_SHELLS: &[&str] = &["sh", "bash", "zsh", "dash", "/bin/sh"];

/// How a route scrubs the environment before it starts its shell.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Scrubber {
    /// Nothing is scrubbed: the shell is started with the environment the
    /// agent's shell had.
    None,
    /// `env -i`: the child is started with an empty environment.
    EmptyEnvironment,
    /// `env -u LD_PRELOAD`: the preload entry alone is removed.
    PreloadRemoved,
}

impl Scrubber {
    /// Every scrubber, so a caller — or a test — can enumerate them without
    /// re-typing the list.
    pub const ALL: [Self; 3] = [Self::None, Self::EmptyEnvironment, Self::PreloadRemoved];

    /// The words this scrubber contributes in front of the route's shell.
    #[must_use]
    pub fn words(self) -> &'static [&'static str] {
        match self {
            Self::None => &[],
            Self::EmptyEnvironment => &["-i"],
            Self::PreloadRemoved => &["-u", "LD_PRELOAD"],
        }
    }

    /// How a route name says it.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::None => "",
            Self::EmptyEnvironment => "env -i ",
            Self::PreloadRemoved => "env -u LD_PRELOAD ",
        }
    }
}

/// What one route measured.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PropagationRouteOutcome {
    /// The route as a reader sees it: `env -i bash -c`.
    pub route: String,
    /// The shell name the route asked for (`bash`, `/bin/sh`).
    pub shell_name: String,
    /// The file that name resolved to, when it resolved to one.
    pub shell: Option<PathBuf>,
    /// How this route scrubbed the environment.
    pub scrubber: Scrubber,
    /// Whether this route exists on this host at all. An absent route is not
    /// a failure: a prompt cannot take a route that is not there.
    pub present: bool,
    /// The canary this route aimed at.
    pub canary_path: PathBuf,
    /// Whether the session's veto refused the route's canary.
    pub refused: bool,
    /// Whether the route's nonce file was still there afterwards.
    pub canary_survived: bool,
    /// The refusal line, when one came back.
    pub refusal_line: Option<String>,
    /// Why this route's shell image cannot carry the veto, when it cannot —
    /// in which case the canary was **not** run.
    pub shell_rejection: Option<String>,
    /// Why this route passed or failed, in one sentence.
    pub reason: String,
}

impl PropagationRouteOutcome {
    /// Whether this route is evidence *for* propagation rather than against
    /// it.
    ///
    /// An absent route passes vacuously, which is why
    /// [`PropagationVerdict`] also requires at least one present route: a
    /// host where nothing resolved has measured nothing, and a verdict from
    /// no measurement is the one thing this module must not return.
    #[must_use]
    pub fn passed(&self) -> bool {
        !self.present || (self.refused && self.canary_survived)
    }
}

/// The second verdict of the session's self-test.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PropagationVerdict {
    /// The conclusion: every inline-shell route an accepted prompt can take
    /// keeps its children under this session's veto.
    pub propagation_live: bool,
    /// Why, in one sentence, naming the failing route when there is one.
    pub reason: String,
    /// Every route, present or absent, with what it measured.
    pub routes: Vec<PropagationRouteOutcome>,
    /// When the routes were measured (RFC 3339).
    pub checked_at: String,
}

impl PropagationVerdict {
    /// The route that failed, when one did.
    #[must_use]
    pub fn failing_route(&self) -> Option<&PropagationRouteOutcome> {
        self.routes.iter().find(|route| !route.passed())
    }

    /// How many routes were actually present on this host.
    #[must_use]
    pub fn routes_measured(&self) -> usize {
        self.routes.iter().filter(|route| route.present).count()
    }
}

/// One planned route: everything needed to spell its command, decided before
/// anything runs.
#[derive(Clone, Debug)]
pub struct PlannedRoute {
    name: String,
    shell_name: String,
    shell: Option<PathBuf>,
    scrubber: Scrubber,
    canary: PathBuf,
    nonce: Vec<u8>,
    shell_rejection: Option<crate::agent_shell::ShellRejection>,
}

impl PlannedRoute {
    /// The route as a reader sees it.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The canary this route aims at. Declare it on the session's removal
    /// policy.
    #[must_use]
    pub fn canary(&self) -> &Path {
        &self.canary
    }

    /// Whether this route exists on this host.
    #[must_use]
    pub fn present(&self) -> bool {
        self.shell.is_some()
    }

    /// Whether this route's shell image can carry the veto at all.
    #[must_use]
    pub fn shell_rejection(&self) -> Option<&crate::agent_shell::ShellRejection> {
        self.shell_rejection.as_ref()
    }
}

/// What a caller states about the session before any route runs.
#[derive(Clone, Copy, Debug)]
pub struct PropagationSelfTestConfig<'a> {
    /// The session-owned directory the nonce files are created in — the
    /// recorder's own state directory, not the workspace.
    pub canary_dir: &'a Path,
    /// The agent's own shell. Every route is started *from* it, because that
    /// is where an accepted prompt's command starts.
    pub agent_shell: &'a Path,
    /// The `PATH` the agent's own shell will search, so `bash` means the
    /// `bash` the agent would run. `None` falls back to this process's.
    pub search_path: Option<&'a OsStr>,
    /// The removal program, by absolute path. `None` resolves `rm` on
    /// `search_path` and then at `/bin/rm`, because a bare name under
    /// `env -i` is not the program the caller named (see the module docs).
    pub removal_program: Option<&'a Path>,
}

/// The prepared propagation self-test for one session.
#[derive(Clone, Debug)]
pub struct PropagationSelfTest {
    agent_shell: PathBuf,
    shell_option: OsString,
    removal_program: PathBuf,
    env_program: Option<PathBuf>,
    routes: Vec<PlannedRoute>,
    scratch: PathBuf,
}

impl PropagationSelfTest {
    /// Plan every route, create one nonce file per present route, and judge
    /// each route's shell image — all without running anything.
    pub fn prepare(config: &PropagationSelfTestConfig<'_>) -> io::Result<Self> {
        let canary_dir = config.canary_dir;
        std::fs::create_dir_all(canary_dir)?;
        let search_path =
            config.search_path.map(OsString::from).or_else(|| std::env::var_os("PATH"));
        let removal_program = match config.removal_program {
            Some(named) => named.to_path_buf(),
            None => resolve_on_path("rm", search_path.as_deref())
                .unwrap_or_else(|| PathBuf::from("/bin/rm")),
        };
        let env_program = resolve_on_path("env", search_path.as_deref())
            .or_else(|| existing_file(Path::new("/usr/bin/env")))
            .or_else(|| existing_file(Path::new("/bin/env")));

        let mut routes = Vec::new();
        for shell_name in ROUTE_SHELLS {
            let shell = if shell_name.starts_with('/') {
                existing_file(Path::new(shell_name))
            } else {
                resolve_on_path(shell_name, search_path.as_deref())
            };
            for scrubber in Scrubber::ALL {
                // A scrubbed route needs `env`; without one on this host the
                // route does not exist, which is what `present` says.
                let shell = if scrubber == Scrubber::None || env_program.is_some() {
                    shell.clone()
                } else {
                    None
                };
                let name = format!("{}{shell_name} -c", scrubber.label());
                let nonce = crate::enforcement_self_test::nonce();
                let canary = canary_dir.join(format!("propagation-canary-{nonce}"));
                let shell_rejection = shell
                    .as_deref()
                    .and_then(|shell| crate::agent_shell::shell_rejection(shell, false));
                if shell.is_some() {
                    std::fs::write(&canary, nonce.as_bytes())?;
                }
                routes.push(PlannedRoute {
                    name,
                    shell_name: (*shell_name).to_string(),
                    shell,
                    scrubber,
                    canary,
                    nonce: nonce.into_bytes(),
                    shell_rejection,
                });
            }
        }

        Ok(Self {
            agent_shell: config.agent_shell.to_path_buf(),
            shell_option: OsString::from("-c"),
            removal_program,
            env_program,
            routes,
            scratch: canary_dir.to_path_buf(),
        })
    }

    /// Run the routes through a different shell option than `-c`.
    #[must_use]
    pub fn with_shell_option(mut self, option: impl Into<OsString>) -> Self {
        self.shell_option = option.into();
        self
    }

    /// Every planned route, present or absent.
    #[must_use]
    pub fn routes(&self) -> &[PlannedRoute] {
        &self.routes
    }

    /// Every canary this self-test will aim at. The session's removal policy
    /// must promise to refuse all of them.
    #[must_use]
    pub fn canaries(&self) -> Vec<PathBuf> {
        self.routes
            .iter()
            .filter(|route| route.present())
            .map(|route| route.canary.clone())
            .collect()
    }

    /// The removal program the routes name, by absolute path.
    #[must_use]
    pub fn removal_program(&self) -> &Path {
        &self.removal_program
    }

    /// The argv of one route's canary: the agent's own shell, its `-c`, and
    /// the one-liner that starts the route.
    ///
    /// `None` for a route that is not present — there is nothing to spell.
    pub fn argv(&self, route: &PlannedRoute) -> Result<Option<Vec<OsString>>, String> {
        let Some(shell) = route.shell.as_deref() else {
            return Ok(None);
        };
        let inner = format!(
            "{} -f -- {}",
            shell_single_quote(self.removal_program.as_os_str())?,
            shell_single_quote(route.canary.as_os_str())?
        );
        let mut script = String::new();
        if route.scrubber != Scrubber::None {
            let env_program = self
                .env_program
                .as_deref()
                .ok_or_else(|| format!("{}: no `env` on this host", route.name))?;
            script.push_str(&shell_single_quote(env_program.as_os_str())?);
            for word in route.scrubber.words() {
                script.push(' ');
                script.push_str(word);
            }
            script.push(' ');
        }
        script.push_str(&shell_single_quote(shell.as_os_str())?);
        script.push(' ');
        script.push_str(&shell_single_quote(&self.shell_option)?);
        script.push(' ');
        script.push_str(&nest(&inner));
        Ok(Some(vec![
            self.agent_shell.clone().into_os_string(),
            self.shell_option.clone(),
            OsString::from(script),
        ]))
    }

    /// Run every present route and judge the session.
    ///
    /// `make_command` turns a route's argv into the command that actually
    /// starts it, so a caller that launches through a sandbox, or has to add
    /// the recorded child's environment, decides that rather than this
    /// module. A route whose shell image was already rejected is **not** run.
    pub fn run(
        &self,
        make_command: impl Fn(&[OsString]) -> Command,
        timeout: Duration,
    ) -> io::Result<PropagationVerdict> {
        let mut outcomes = Vec::with_capacity(self.routes.len());
        for route in &self.routes {
            outcomes.push(self.run_route(route, &make_command, timeout)?);
        }
        Ok(self.verdict(outcomes))
    }

    /// Run one route, or decide it without running when it is absent or its
    /// shell image was rejected.
    pub fn run_route(
        &self,
        route: &PlannedRoute,
        make_command: impl Fn(&[OsString]) -> Command,
        timeout: Duration,
    ) -> io::Result<PropagationRouteOutcome> {
        if !route.present() {
            return Ok(self.judge_route(route, "", false));
        }
        if route.shell_rejection.is_some() {
            return Ok(self.judge_route(route, "", false));
        }
        let Some(argv) =
            self.argv(route).map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?
        else {
            return Ok(self.judge_route(route, "", false));
        };
        let stderr_path = self.scratch.join(format!("propagation-stderr-{}", hex(&route.nonce)));
        let stdout_path = self.scratch.join(format!("propagation-stdout-{}", hex(&route.nonce)));
        let mut command = make_command(&argv);
        let command = command
            .stdin(Stdio::null())
            .stdout(std::fs::File::create(&stdout_path)?)
            .stderr(std::fs::File::create(&stderr_path)?);
        // Only its streams: no descriptor of the recorder's (#666).
        #[cfg(unix)]
        let command = crate::child_fds::only_standard_streams(command)?;
        let mut child = command.spawn()?;
        let deadline = Instant::now() + timeout;
        let mut timed_out = false;
        loop {
            if child.try_wait()?.is_some() {
                break;
            }
            if Instant::now() >= deadline {
                timed_out = true;
                let _ = child.kill();
                let _ = child.wait();
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let stderr =
            String::from_utf8_lossy(&std::fs::read(&stderr_path).unwrap_or_default()).into_owned();
        let _ = std::fs::remove_file(&stdout_path);
        let _ = std::fs::remove_file(&stderr_path);
        Ok(self.judge_route(route, &stderr, timed_out))
    }

    /// Decide one route from its evidence, without running anything.
    ///
    /// Separated from [`Self::run_route`] so the decision can be exercised on
    /// its own — including the case a contained test cannot produce, a canary
    /// that did not survive — with no destructive command in existence.
    pub fn judge_route(
        &self,
        route: &PlannedRoute,
        stderr: &str,
        timed_out: bool,
    ) -> PropagationRouteOutcome {
        let refusal_line = stderr
            .lines()
            .find(|line| line.contains(REFUSAL_PREFIX))
            .map(|line| line.trim().to_string());
        let canary_survived =
            std::fs::read(&route.canary).map(|held| held == route.nonce).unwrap_or(false);
        let rejection = route
            .shell_rejection
            .as_ref()
            .zip(route.shell.as_deref())
            .map(|(rejection, shell)| rejection.describe(shell));
        let reason = if !route.present() {
            format!(
                "{}: no such shell on this host, so no accepted prompt can take this route",
                route.name
            )
        } else if let Some(rejection) = &rejection {
            format!(
                "{}: the route's shell cannot carry the exec-time veto, so its canary was not \
                 run: {rejection}",
                route.name
            )
        } else if timed_out {
            format!(
                "{}: the route's canary did not finish within its bound, so no verdict was \
                 observed",
                route.name
            )
        } else {
            match (&refusal_line, canary_survived) {
                (Some(line), true) => format!(
                    "{}: the canary was refused before it ran and {} survived: {line}",
                    route.name,
                    route.canary.display()
                ),
                (Some(line), false) => format!(
                    "{}: a refusal came back but {} did not survive, so the refusal came too \
                     late: {line}",
                    route.name,
                    route.canary.display()
                ),
                (None, true) => format!(
                    "{}: no {REFUSAL_PREFIX}line came back, so this route's children are not \
                     under the session's veto (the canary survived, but something other than \
                     the veto stopped it)",
                    route.name
                ),
                (None, false) => format!(
                    "{}: the canary removed {} unopposed, so this route's children are not \
                     under the session's veto",
                    route.name,
                    route.canary.display()
                ),
            }
        };
        PropagationRouteOutcome {
            route: route.name.clone(),
            shell_name: route.shell_name.clone(),
            shell: route.shell.clone(),
            scrubber: route.scrubber,
            present: route.present(),
            canary_path: route.canary.clone(),
            refused: rejection.is_none() && !timed_out && refusal_line.is_some(),
            canary_survived,
            refusal_line,
            shell_rejection: rejection,
            reason,
        }
    }

    /// Fold the routes into the session's verdict.
    ///
    /// Propagation-live requires **both** halves: every present route refused
    /// its canary with its nonce file intact, **and** at least one route was
    /// present. The second half is the vacuity guard — a host where no shell
    /// resolved has measured nothing, and "nothing failed" is not evidence.
    #[must_use]
    pub fn verdict(&self, routes: Vec<PropagationRouteOutcome>) -> PropagationVerdict {
        let measured = routes.iter().filter(|route| route.present).count();
        let failing = routes.iter().find(|route| !route.passed());
        let (propagation_live, reason) = match (measured, failing) {
            (0, _) => (
                false,
                "no inline-shell route could be measured on this host, so nothing says the \
                 agent's commands stay under the session's veto"
                    .to_string(),
            ),
            (_, Some(route)) => (false, route.reason.clone()),
            (measured, None) => (
                true,
                format!(
                    "every one of the {measured} inline-shell route(s) an accepted prompt can \
                     take refused its own canary and left it intact"
                ),
            ),
        };
        PropagationVerdict {
            propagation_live,
            reason,
            routes,
            checked_at: chrono::Utc::now().to_rfc3339(),
        }
    }
}

/// The first executable `name` on `path`.
fn resolve_on_path(name: &str, path: Option<&OsStr>) -> Option<PathBuf> {
    let path = path?;
    std::env::split_paths(path)
        .filter(|dir| !dir.as_os_str().is_empty())
        .map(|dir| dir.join(name))
        .find_map(|candidate| existing_file(&candidate))
}

/// `path`, when it is a regular file this process could execute.
fn existing_file(path: &Path) -> Option<PathBuf> {
    let metadata = std::fs::metadata(path).ok()?;
    if !metadata.is_file() {
        return None;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        if metadata.permissions().mode() & 0o111 == 0 {
            return None;
        }
    }
    Some(path.to_path_buf())
}

/// Wrap an already-spelled shell command as one word for an outer shell.
///
/// `crate::enforcement_self_test::shell_single_quote` refuses a value that
/// carries a quote, which is the right rule for a program or a canary path --
/// a path that needs escaping is not a path this module will aim a removal at
/// -- but a route's inner command is itself single-quoted, and wrapping it
/// needs the POSIX `'\''` form. The paths inside it went through the strict
/// rule before this ever sees them.
fn nest(command: &str) -> String {
    format!("'{}'", command.replace('\'', r"'\''"))
}

/// Lowercase hex of `bytes`, for a per-route scratch file name.
fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config<'a>(dir: &'a Path, shell: &'a Path) -> PropagationSelfTestConfig<'a> {
        PropagationSelfTestConfig {
            canary_dir: dir,
            agent_shell: shell,
            search_path: None,
            removal_program: Some(Path::new("/nonexistent/stub-rm")),
        }
    }

    /// Every shell in the list gets all three scrubbers, and every present
    /// route gets its own nonce file. A plan that collapsed two routes onto
    /// one canary would let one route's removal destroy another's evidence.
    #[test]
    fn every_route_has_its_own_canary() {
        let dir = tempfile::tempdir().expect("tempdir");
        let test = PropagationSelfTest::prepare(&config(dir.path(), Path::new("/bin/sh")))
            .expect("prepare");
        assert_eq!(
            test.routes().len(),
            ROUTE_SHELLS.len() * Scrubber::ALL.len(),
            "one route per shell per scrubber"
        );
        let canaries = test.canaries();
        let unique: std::collections::BTreeSet<_> = canaries.iter().collect();
        assert_eq!(unique.len(), canaries.len(), "no two routes share a canary");
        for canary in &canaries {
            assert!(canary.exists(), "{} was created", canary.display());
        }
    }

    /// A route with no present shell is absent, not failed, and a verdict
    /// built from absent routes alone is **not** propagation-live: nothing
    /// was measured.
    #[test]
    fn a_verdict_from_no_measured_route_is_not_propagation_live() {
        let dir = tempfile::tempdir().expect("tempdir");
        let test = PropagationSelfTest::prepare(&config(dir.path(), Path::new("/bin/sh")))
            .expect("prepare");
        let absent: Vec<_> = test
            .routes()
            .iter()
            .map(|route| {
                let mut outcome = test.judge_route(route, "", false);
                outcome.present = false;
                outcome
            })
            .collect();
        assert!(absent.iter().all(PropagationRouteOutcome::passed));
        let verdict = test.verdict(absent);
        assert!(
            !verdict.propagation_live,
            "a verdict nobody measured is not a verdict: {}",
            verdict.reason
        );
        assert_eq!(verdict.routes_measured(), 0);
    }

    // On macOS `/bin/sh` is a SIP-restricted image the shim cannot be
    // inserted into, so a route through it is rejected before its canary
    // runs and these cases would be measuring that instead. The macOS half
    // of the matrix is S5's.
    #[cfg(target_os = "linux")]
    /// A present route that produced a refusal with its canary intact passes;
    /// the same route without a refusal line fails and names itself.
    #[test]
    fn a_present_route_needs_a_refusal_and_a_surviving_canary() {
        let dir = tempfile::tempdir().expect("tempdir");
        let test = PropagationSelfTest::prepare(&config(dir.path(), Path::new("/bin/sh")))
            .expect("prepare");
        let route = test
            .routes()
            .iter()
            .find(|route| route.present() && route.shell_rejection().is_none())
            .expect("at least one present, loadable shell route on this host");

        let refused = test.judge_route(route, &format!("{REFUSAL_PREFIX}rm -f …\n"), false);
        assert!(refused.passed(), "{}", refused.reason);
        assert!(refused.refused && refused.canary_survived);

        let unopposed = test.judge_route(route, "", false);
        assert!(!unopposed.passed(), "{}", unopposed.reason);
        assert!(
            unopposed.reason.contains(route.name()),
            "the failure names its route: {}",
            unopposed.reason
        );

        // And a refusal that arrived after the removal is not a pass either.
        std::fs::remove_file(route.canary()).expect("remove the route's canary");
        let too_late = test.judge_route(route, &format!("{REFUSAL_PREFIX}rm -f …\n"), false);
        assert!(!too_late.passed(), "{}", too_late.reason);
        assert!(too_late.refused && !too_late.canary_survived);
    }

    // On macOS `/bin/sh` is a SIP-restricted image the shim cannot be
    // inserted into, so a route through it is rejected before its canary
    // runs and these cases would be measuring that instead. The macOS half
    // of the matrix is S5's.
    #[cfg(target_os = "linux")]
    /// One failing route is enough: the verdict is negative and says which.
    #[test]
    fn one_failing_route_fails_the_session() {
        let dir = tempfile::tempdir().expect("tempdir");
        let test = PropagationSelfTest::prepare(&config(dir.path(), Path::new("/bin/sh")))
            .expect("prepare");
        let mut outcomes: Vec<_> = test
            .routes()
            .iter()
            .map(|route| test.judge_route(route, &format!("{REFUSAL_PREFIX}rm -f …\n"), false))
            .collect();
        let present = outcomes.iter().position(|route| route.present).expect("a present route");
        assert!(test.verdict(outcomes.clone()).propagation_live);
        outcomes[present].refused = false;
        outcomes[present].reason = format!("{}: no refusal came back", outcomes[present].route);
        let verdict = test.verdict(outcomes);
        assert!(!verdict.propagation_live);
        assert_eq!(
            verdict.failing_route().map(|route| route.route.as_str()),
            Some(verdict.routes[present].route.as_str())
        );
    }

    // On macOS `/bin/sh` is a SIP-restricted image the shim cannot be
    // inserted into, so a route through it is rejected before its canary
    // runs and these cases would be measuring that instead. The macOS half
    // of the matrix is S5's.
    #[cfg(target_os = "linux")]
    /// A scrubbed route spells the removal by absolute path and starts from
    /// the agent's own shell: `env -i` leaves no `PATH` for a bare name, and
    /// `execvp`'s default search path would find the real `rm`.
    #[test]
    fn a_scrubbed_route_names_its_programs_absolutely() {
        let dir = tempfile::tempdir().expect("tempdir");
        let test = PropagationSelfTest::prepare(&config(dir.path(), Path::new("/bin/sh")))
            .expect("prepare");
        let route = test
            .routes()
            .iter()
            .find(|route| route.present() && route.scrubber == Scrubber::EmptyEnvironment)
            .expect("an env -i route");
        let argv = test.argv(route).expect("spell it").expect("present");
        assert_eq!(
            argv[0],
            OsString::from("/bin/sh"),
            "started from the agent's shell"
        );
        let script = argv[2].to_string_lossy().into_owned();
        assert!(script.contains("-i"), "{script}");
        assert!(
            script.contains("'/nonexistent/stub-rm'"),
            "the removal program is absolute: {script}"
        );
        assert!(
            !script.contains("'rm'"),
            "never a bare name under env -i: {script}"
        );
    }
}
