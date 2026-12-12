// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A ZCode launch never reads or writes through a symbolic link in its home.
//!
//! fleet-review-1, finding 4: `prepare_home` wrote `provider_config.json`
//! and `cli/config.json` with `create_dir_all` and `fs::write`, and read the
//! runtime configuration back with `fs::read`, all of which follow symbolic
//! links. A launch home can be shared between sessions, and every agent that
//! ran in it could write it: a `.zcode`, a directory below it or the file
//! itself replaced by a link to a file outside the home had the launcher —
//! which runs outside the agent's sandbox — read that file and overwrite it
//! with ZCode's runtime configuration (or the provider file with its API
//! key). The launch now walks each location with the managed-home safety
//! walk (`agent_config::keyed_files::unsafe_location`), reads with
//! `O_NOFOLLOW`, and writes a new private file that it renames into place.
//!
//! Each case plants a link in a fresh home whose target lies outside it,
//! plans a launch, and checks that the target is untouched and the launch
//! refused, naming the link. The control launches into a clean home and
//! checks the files it writes are private regular files. Hermetic: nothing
//! runs, and the full output goes to a log file named on failure.
#![cfg(all(unix, feature = "zcode"))]

use ah_agents::AgentLaunchConfig;
use ah_agents::zcode::{ZcodeAgent, ZcodeLaunchMode};
use ah_domain_types::{AgentOutputConfig, AgentUiStyle, OutputFormat};
use std::io::Write as _;
use std::os::unix::fs::{PermissionsExt as _, symlink};
use std::path::{Path, PathBuf};
use tempfile::TempDir;

/// What a victim file outside the home holds before the launch.
const VICTIM: &str = "{\"victim\":\"left alone\"}";

/// A per-test log holding the full output; failures are collected and the
/// test fails at the end naming the first one and the log (with its size).
struct TestLog {
    path: PathBuf,
    failures: Vec<String>,
}

impl TestLog {
    fn new(test: &str) -> Self {
        let dir = std::env::temp_dir().join("ah-agents-zcode-test-logs");
        std::fs::create_dir_all(&dir).expect("create the test log directory");
        let path = dir.join(format!("{test}-{}.log", std::process::id()));
        std::fs::write(&path, "").expect("create the test log");
        Self {
            path,
            failures: Vec::new(),
        }
    }

    fn record(&self, section: &str, text: &str) {
        let mut file =
            std::fs::OpenOptions::new().append(true).open(&self.path).expect("open the log");
        let _ = writeln!(file, "── {section} ──\n{text}");
    }

    fn check(&mut self, condition: bool, message: &str) {
        if !condition {
            self.record("FAILURE", message);
            self.failures.push(message.to_owned());
        }
    }

    fn finish(self) {
        if self.failures.is_empty() {
            return;
        }
        let size = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
        panic!(
            "{} check(s) failed, the first: {} (all of them in the full log: {}, {size} bytes)",
            self.failures.len(),
            self.failures[0],
            self.path.display()
        );
    }
}

/// `<root>/home`, `<root>/repo` and `<root>/outside` under a private
/// temporary root (the build's own temporary directory).
struct Fixture {
    _root: TempDir,
    home: PathBuf,
    repo: PathBuf,
    outside: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let root = TempDir::new_in(env!("CARGO_TARGET_TMPDIR")).expect("temporary root");
        let home = root.path().join("home");
        let repo = root.path().join("repo");
        let outside = root.path().join("outside");
        for dir in [&home, &repo, &outside] {
            std::fs::create_dir_all(dir).expect("create a fixture directory");
        }
        Self {
            _root: root,
            home,
            repo,
            outside,
        }
    }

    /// A headless turn into the fixture's home, routed to an LLM endpoint so
    /// that both the provider file and the runtime configuration are written.
    fn config(&self) -> AgentLaunchConfig {
        AgentLaunchConfig::new(&self.home)
            .working_dir(&self.repo)
            .copy_credentials(false)
            .unrestricted(true)
            .interactive(false)
            .prompt("fix the test")
            .api_server("http://127.0.0.1:9/v1")
            .api_key("sk-zcode-home-symlink-test")
            .output_config(AgentOutputConfig {
                output_format: OutputFormat::StreamJson,
                agent_ui_style: AgentUiStyle::Native,
                non_interactive: true,
            })
    }
}

async fn plan(config: AgentLaunchConfig) -> Result<(), String> {
    ZcodeAgent::with_binary("zcode")
        .prepare_launch_mode(config, ZcodeLaunchMode::Prompt { resume: None })
        .await
        .map(|_| ())
        .map_err(|error| error.to_string())
}

/// Every file below `dir` (recursively), as paths.
fn files_below(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(next) = stack.pop() {
        for entry in std::fs::read_dir(&next).into_iter().flatten().flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else {
                out.push(path);
            }
        }
    }
    out.sort();
    out
}

/// The defect: a link in the shared home to a location outside it. After
/// the fix each launch is refused, naming the link, and nothing outside the
/// home is read into the launch or changed; at the base the launcher wrote
/// ZCode's configuration (and the API key) through the link.
#[tokio::test]
async fn zcode_launch_never_writes_through_a_symbolic_link_in_its_home() {
    let mut log = TestLog::new("zcode_launch_never_writes_through_a_symbolic_link_in_its_home");
    // (case, the link inside the home relative to it, whether it links a
    // directory)
    let cases: [(&str, &str, bool); 4] = [
        ("the runtime configuration", ".zcode/cli/config.json", false),
        ("the provider file", ".zcode/v2/provider_config.json", false),
        ("ZCode's data root", ".zcode", true),
        ("the runtime configuration's directory", ".zcode/cli", true),
    ];
    for (case, relative, is_dir) in cases {
        let fx = Fixture::new();
        let link = fx.home.join(relative);
        std::fs::create_dir_all(link.parent().expect("a parent")).expect("create the parent");
        let target = if is_dir {
            let target = fx.outside.join("linked-dir");
            std::fs::create_dir_all(&target).expect("create the link target directory");
            target
        } else {
            let target = fx.outside.join("victim.json");
            std::fs::write(&target, VICTIM).expect("write the victim");
            target
        };
        symlink(&target, &link).expect("plant the link");
        let planned = plan(fx.config()).await;
        log.record(case, &format!("{planned:?}"));
        match &planned {
            Ok(()) => log.check(
                false,
                &format!("{case}: the launch was planned through {}", link.display()),
            ),
            Err(message) => log.check(
                message.contains(&link.display().to_string()),
                &format!(
                    "{case}: the refusal names the link {}: {message}",
                    link.display()
                ),
            ),
        }
        if is_dir {
            let written = files_below(&target);
            log.check(
                written.is_empty(),
                &format!("{case}: the launch wrote {written:?} through the link"),
            );
        } else {
            let now = std::fs::read_to_string(&target).unwrap_or_default();
            log.check(
                now == VICTIM,
                &format!("{case}: the file outside the home now holds {now:?}"),
            );
        }
        log.check(
            std::fs::symlink_metadata(&link).is_ok_and(|m| m.file_type().is_symlink()),
            &format!("{case}: the planted link is left as it was"),
        );
    }

    // The control: a clean home gets both files, as private regular files.
    let fx = Fixture::new();
    let planned = plan(fx.config()).await;
    log.record("clean home", &format!("{planned:?}"));
    log.check(
        planned.is_ok(),
        &format!("a clean home launches: {planned:?}"),
    );
    for relative in [".zcode/cli/config.json", ".zcode/v2/provider_config.json"] {
        let path = fx.home.join(relative);
        let metadata = std::fs::symlink_metadata(&path);
        log.check(
            metadata
                .as_ref()
                .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o777 == 0o600),
            &format!("{relative} is a private regular file: {metadata:?}"),
        );
    }
    let leftovers: Vec<PathBuf> = files_below(&fx.home)
        .into_iter()
        .filter(|path| path.to_string_lossy().contains(".ah-zcode-"))
        .collect();
    log.check(
        leftovers.is_empty(),
        &format!("no temporary file is left: {leftovers:?}"),
    );
    log.finish();
}
