// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Per the Logging Guidelines, test code may use print macros for progress.
#![allow(clippy::disallowed_methods)]
#![allow(clippy::print_stderr)]
#![cfg(target_os = "linux")]

//! An interactive Codex launched by Agent Harbor in an **isolated** session
//! home starts without "Hooks need review" for hooks the user already
//! trusted, and Codex keeps asking for a hook the user did not trust
//! (`specs/3rd-Party-Agents/Codex.md` § "Hook trust follows a relocated
//! `CODEX_HOME`"; FC4 UXFIX 5 and HL18 of
//! `milestones/2026-10-16-Host-Home-Launch-Composition.milestones.org`).
//!
//! The session home gets a copy of the user's `config.toml`, so Codex sees
//! the user's `[hooks]` under a new path, which its trust state (keyed by
//! path) does not name. The held-login launch, whose session directory links
//! the user's files instead, is covered by
//! `held_login_remote_launch_e2e.rs`
//! (`e2e_real_codex_tui_on_a_held_login_asks_no_hooks_review`).
//!
//! * `real_codex_isolated_home_keeps_the_users_hook_trust`: the user's
//!   `UserPromptSubmit` hook, trusted in their `~/.codex/config.toml`, and
//!   Agent Harbor's own notification hooks are all active at start, no review
//!   is asked, and the user's `config.toml` is not written.
//! * `real_codex_isolated_home_still_reviews_a_changed_hook`: the same hook
//!   with a trust hash that is not its own (a hook changed since the user
//!   trusted it) still opens the review: the carried trust is the user's,
//!   never a blanket one.
//!
//! The launch runs in a pane of a private tmux server (`tmux -L <unique> -f
//! /dev/null` under its own `TMUX_TMPDIR`, killed at the end). HOME,
//! `_AH_TEST_HOME`, `AH_HOME` and `XDG_RUNTIME_DIR` are temporary
//! directories; Codex gets a dummy API key and no prompt is submitted, so no
//! model request is made. Whether a hook runs is read from Codex's own
//! `/hooks` browser, whose "Active" count is the hooks Codex will run
//! (enabled and trusted, `codex-rs/hooks/src/engine/discovery.rs`).
//!
//! # Mocks
//!
//! - **The version Codex reports to Agent Harbor** (the first test): the
//!   launch's `AH_CODEX_BINARY` is a two-line script that answers
//!   `--version` with `codex-cli 0.162.1` and runs the real Codex for
//!   everything else. Agent Harbor installs its notification hook only for a
//!   Codex version whose hook contract was verified (0.162.1), and the
//!   installed Codex is newer, so without it the launch would carry no hook
//!   of Agent Harbor's and the test could not show that the user's trust and
//!   Agent Harbor's own share the one `-c hooks={…}` override without either
//!   replacing the other. The TUI, the hooks and their trust are the real
//!   Codex's.
//!
//! Needs `tmux` and the real Codex (`AH_CODEX_BINARY`, else `codex` on
//! `PATH`); skips with a message naming the missing one.

#[path = "common/private_tmux.rs"]
mod private_tmux;

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use private_tmux::{
    CODEX_HOOKS_REVIEW, CodexStart, PrivateTmux, shell_quote, start_codex, tmux_available,
};

const SCREEN_TIMEOUT: Duration = Duration::from_secs(60);

struct TestLog {
    file: std::fs::File,
    path: PathBuf,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join("ah_cli_test_logs");
        std::fs::create_dir_all(&dir).expect("create log dir");
        let path = dir.join(format!("{name}-{}.log", std::process::id()));
        let file = std::fs::File::create(&path).expect("create log");
        Self { file, path }
    }

    fn line(&mut self, text: impl AsRef<str>) {
        let _ = writeln!(self.file, "{}", text.as_ref());
    }
}

/// The real Codex: `AH_CODEX_BINARY`, else `codex` on `PATH`.
fn real_codex() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("AH_CODEX_BINARY").filter(|value| !value.is_empty()) {
        return Some(PathBuf::from(path));
    }
    which::which("codex").ok()
}

/// A temporary world: HOME (the user's `~/.codex` with a dummy API key and a
/// trusted hook), AH_HOME, a git working copy and a short runtime directory.
struct World {
    root: tempfile::TempDir,
    runtime: tempfile::TempDir,
}

/// The user's hook: it reads its payload and appends a line to `marker`.
fn user_hook_command(marker: &Path) -> String {
    format!(
        "cat > /dev/null; echo user-hook >> {}",
        shell_quote(&marker.display().to_string())
    )
}

impl World {
    fn new() -> Self {
        let root = tempfile::tempdir().expect("temp root");
        for dir in ["home/.codex", "ah-home", "work"] {
            std::fs::create_dir_all(root.path().join(dir)).expect("mkdir");
        }
        let work = root.path().join("work");
        for args in [
            &["init", "-q"][..],
            &[
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@example.invalid",
                "commit",
                "-q",
                "--allow-empty",
                "-m",
                "init",
            ],
        ] {
            let status = Command::new("git").args(args).current_dir(&work).status().expect("git");
            assert!(status.success(), "git {args:?}");
        }
        std::fs::write(
            root.path().join("home/.codex/auth.json"),
            r#"{"auth_mode":"apikey","OPENAI_API_KEY":"sk-uxfix-dummy-not-a-key"}"#,
        )
        .expect("seed auth.json");
        let runtime =
            tempfile::Builder::new().prefix("ahux").tempdir_in("/tmp").expect("runtime dir");
        Self { root, runtime }
    }

    fn home(&self) -> PathBuf {
        self.root.path().join("home")
    }

    fn user_codex(&self) -> PathBuf {
        self.home().join(".codex").canonicalize().expect("canonical ~/.codex")
    }

    fn marker(&self) -> PathBuf {
        self.root.path().join("user-hook.log")
    }

    /// The user's `config.toml`: no analytics or update check (nothing
    /// leaves the host), the user's `UserPromptSubmit` hook, and its trust
    /// recorded as Codex records it (keyed by this file's path) with
    /// `trusted_hash`.
    fn write_user_config(&self, trusted_hash: &str) {
        let source = self.user_codex().join("config.toml");
        let body = format!(
            "check_for_update_on_startup = false\n\n[analytics]\nenabled = false\n\n\
             [[hooks.UserPromptSubmit]]\n[[hooks.UserPromptSubmit.hooks]]\ntype = \"command\"\n\
             command = {}\n\n[hooks.state.{}]\ntrusted_hash = {}\n",
            toml::Value::String(user_hook_command(&self.marker())),
            toml::Value::String(format!("{}:user_prompt_submit:0:0", source.display())),
            toml::Value::String(trusted_hash.to_string()),
        );
        std::fs::write(&source, body).expect("user config.toml");
    }

    /// The hash Codex computes for the user's hook.
    fn user_hook_hash(&self) -> String {
        ah_agents::agent_compaction::launch::codex_hook_trust_hash(
            "user_prompt_submit",
            &user_hook_command(&self.marker()),
        )
    }

    /// A script running `ah codex <the --ah-lite composition, isolated home>
    /// -- --dangerously-bypass-approvals-and-sandbox` with only the isolated
    /// environment, then keeping the pane open.
    fn launch_script(&self, codex: &Path) -> String {
        let ah = env!("CARGO_BIN_EXE_ah");
        let mut vars: Vec<(&str, String)> = vec![
            ("PATH", std::env::var("PATH").unwrap_or_default()),
            ("HOME", self.home().display().to_string()),
            ("_AH_TEST_HOME", self.home().display().to_string()),
            (
                "AH_HOME",
                self.root.path().join("ah-home").display().to_string(),
            ),
            ("XDG_RUNTIME_DIR", self.runtime.path().display().to_string()),
            ("TERM", "xterm-256color".to_string()),
            ("AH_CODEX_BINARY", codex.display().to_string()),
        ];
        for keep in ["AH_DEV_MODE", "AH_SANDBOX_TOOLS_DIR"] {
            if let Ok(value) = std::env::var(keep) {
                vars.push((keep, value));
            }
        }
        if let Some(proxy) = ah_test_paths::find_executable("llm-api-proxy") {
            vars.push(("AH_LLM_API_PROXY_BIN", proxy.display().to_string()));
        }
        if let Some(shim) = ah_test_paths::find_shared_library("ah_command_trace_shim") {
            vars.push(("AH_CMDTRACE_SHIM_PATH", shim.display().to_string()));
        }
        let env: Vec<String> = vars
            .iter()
            .map(|(key, value)| format!("{key}={}", shell_quote(value)))
            .collect();
        format!(
            "cd {work} && env -i {env} {ah} codex --no-sandbox --working-copy in-place \
             --fs-snapshots disable --home-isolation isolated -- \
             --dangerously-bypass-approvals-and-sandbox; echo AH-EXITED $?; sleep 600",
            work = shell_quote(&self.root.path().join("work").display().to_string()),
            env = env.join(" "),
            ah = shell_quote(ah),
        )
    }
}

/// The `Installed` and `Active` counts of `event`'s row in Codex's `/hooks`
/// browser.
fn hook_counts(screen: &str, event: &str) -> Option<(u32, u32)> {
    let line = screen.lines().find(|line| {
        line.trim_start().trim_start_matches('›').split_whitespace().next() == Some(event)
    })?;
    let mut numbers = line.split_whitespace().filter_map(|word| word.parse::<u32>().ok());
    Some((numbers.next()?, numbers.next()?))
}

/// The user's `config.toml` bytes, to show the launch did not write it.
fn user_config_bytes(world: &World) -> Vec<u8> {
    std::fs::read(world.home().join(".codex/config.toml")).expect("read user config.toml")
}

#[test]
fn real_codex_isolated_home_keeps_the_users_hook_trust() {
    let name = "real_codex_isolated_home_keeps_the_users_hook_trust";
    if !tmux_available() {
        eprintln!("SKIP {name}: tmux is not installed");
        return;
    }
    let Some(codex) = real_codex() else {
        eprintln!("SKIP {name}: Codex is not installed (AH_CODEX_BINARY or codex on PATH)");
        return;
    };
    let mut log = TestLog::new(name);
    let world = World::new();
    world.write_user_config(&world.user_hook_hash());
    let before = user_config_bytes(&world);

    // The version seam (see the header): Agent Harbor installs its own
    // notification hooks for the version it is told.
    let wrapper = world.root.path().join("codex-0.162.1");
    std::fs::write(
        &wrapper,
        format!(
            "#!/bin/sh\n[ \"$1\" = --version ] && {{ echo 'codex-cli 0.162.1'; exit 0; }}\nexec {} \"$@\"\n",
            shell_quote(&codex.display().to_string())
        ),
    )
    .expect("version wrapper");
    let mut permissions = std::fs::metadata(&wrapper).expect("wrapper").permissions();
    std::os::unix::fs::PermissionsExt::set_mode(&mut permissions, 0o755);
    std::fs::set_permissions(&wrapper, permissions).expect("chmod wrapper");

    let tmux = PrivateTmux::start(
        &world.runtime.path().join("tmux"),
        "hooktrust",
        &world.launch_script(&wrapper),
        160,
        45,
    );
    let screen = match start_codex(&tmux, SCREEN_TIMEOUT) {
        Ok(CodexStart::Composer(screen)) => screen,
        Ok(CodexStart::HooksReview(screen)) => panic!(
            "Codex asked to review hooks the user had trusted; screen:\n{screen}\nlog: {}",
            log.path.display()
        ),
        Err(failure) => panic!("{failure}\nlog: {}", log.path.display()),
    };
    log.line(format!("== started\n{screen}"));

    // Codex's own account of the hooks it will run.
    tmux.type_text("/hooks");
    std::thread::sleep(Duration::from_millis(500));
    tmux.keys(&["Enter"]);
    let hooks = tmux
        .wait_until(
            SCREEN_TIMEOUT,
            |_| {},
            |screen| hook_counts(screen, "UserPromptSubmit").is_some(),
        )
        .unwrap_or_else(|screen| panic!("the /hooks browser did not open; screen:\n{screen}"));
    log.line(format!("== /hooks\n{hooks}"));
    assert!(
        !hooks.contains("need review") && !hooks.contains("needs review"),
        "no hook awaits review:\n{hooks}"
    );
    // The user's hook and Agent Harbor's notification hook on
    // `UserPromptSubmit`, Agent Harbor's alone on `PostToolUse`: installed,
    // and every one of them active.
    assert_eq!(
        hook_counts(&hooks, "UserPromptSubmit"),
        Some((2, 2)),
        "the user's hook and Agent Harbor's both run:\n{hooks}"
    );
    assert_eq!(
        hook_counts(&hooks, "PostToolUse"),
        Some((1, 1)),
        "Agent Harbor's notification hook runs:\n{hooks}"
    );
    assert_eq!(
        user_config_bytes(&world),
        before,
        "the user's config.toml is not written"
    );
}

#[test]
fn real_codex_isolated_home_still_reviews_a_changed_hook() {
    let name = "real_codex_isolated_home_still_reviews_a_changed_hook";
    if !tmux_available() {
        eprintln!("SKIP {name}: tmux is not installed");
        return;
    }
    let Some(codex) = real_codex() else {
        eprintln!("SKIP {name}: Codex is not installed (AH_CODEX_BINARY or codex on PATH)");
        return;
    };
    let mut log = TestLog::new(name);
    let world = World::new();
    // Trust recorded for another command: the hook changed since.
    world.write_user_config(&ah_agents::agent_compaction::launch::codex_hook_trust_hash(
        "user_prompt_submit",
        "echo the hook the user once trusted",
    ));
    let before = user_config_bytes(&world);
    let tmux = PrivateTmux::start(
        &world.runtime.path().join("tmux"),
        "hookreview",
        &world.launch_script(&codex),
        160,
        45,
    );
    let screen = match start_codex(&tmux, SCREEN_TIMEOUT) {
        Ok(CodexStart::HooksReview(screen)) => screen,
        Ok(CodexStart::Composer(screen)) => panic!(
            "Codex started without reviewing a hook whose trust does not match it; screen:\n\
             {screen}\nlog: {}",
            log.path.display()
        ),
        Err(failure) => panic!("{failure}\nlog: {}", log.path.display()),
    };
    log.line(format!("== started\n{screen}"));
    assert!(
        screen.contains(CODEX_HOOKS_REVIEW) && screen.contains("1 hook is new or changed"),
        "Codex asks to review the changed hook; screen:\n{screen}\nlog: {}",
        log.path.display()
    );
    assert_eq!(
        user_config_bytes(&world),
        before,
        "the user's config.toml is not written"
    );
}
