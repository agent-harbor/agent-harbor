// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use std::path::PathBuf;

use ah_cli::editor::{EditorLaunchArgs, SupportedEditor, build_launch_plan};

#[test]
fn editor_launch_builds_sandboxed_neovim_environment() {
    let cwd = std::env::current_dir().expect("current dir");
    let args = EditorLaunchArgs {
        editor: "nvim".to_string(),
        sandboxed: true,
        cwd: Some(cwd.clone()),
        daemon_url: Some("http://127.0.0.1:4317".to_string()),
        daemon_pid_file: Some(PathBuf::from("/tmp/ah-daemon.pid")),
        webui_pid_file: Some(PathBuf::from("/tmp/ah-webui.pid")),
        dry_run: true,
        args: vec!["--headless".to_string(), "src/lib.rs".to_string()],
    };

    let plan = build_launch_plan(&args).expect("launch plan");

    assert_eq!(plan.editor, SupportedEditor::Neovim);
    assert_eq!(plan.binary, "nvim");
    assert_eq!(plan.cwd, cwd);
    assert_eq!(plan.args, ["--headless", "src/lib.rs"]);
    assert_eq!(plan.env.get("AH_SANDBOXED").map(String::as_str), Some("1"));
    assert_eq!(
        plan.env.get("AH_DAEMON_URL").map(String::as_str),
        Some("http://127.0.0.1:4317")
    );
    assert_eq!(
        plan.env.get("AH_DAEMON_PID_FILE").map(String::as_str),
        Some("/tmp/ah-daemon.pid")
    );
    assert_eq!(
        plan.env.get("AH_WEBUI_PID_FILE").map(String::as_str),
        Some("/tmp/ah-webui.pid")
    );
}

#[test]
fn editor_launch_accepts_emacs_and_vim_aliases() {
    let cwd = std::env::current_dir().expect("current dir");
    for (editor, expected_kind, expected_binary) in [
        ("emacs", SupportedEditor::Emacs, "emacs"),
        ("neovim", SupportedEditor::Neovim, "nvim"),
        ("vim", SupportedEditor::Neovim, "nvim"),
    ] {
        let args = EditorLaunchArgs {
            editor: editor.to_string(),
            sandboxed: false,
            cwd: Some(cwd.clone()),
            daemon_url: None,
            daemon_pid_file: None,
            webui_pid_file: None,
            dry_run: true,
            args: Vec::new(),
        };
        let plan = build_launch_plan(&args).expect("launch plan");
        assert_eq!(plan.editor, expected_kind);
        assert_eq!(plan.binary, expected_binary);
        assert!(!plan.env.contains_key("AH_SANDBOXED"));
    }
}

#[test]
fn editor_launch_cli_parses_trailing_editor_args() {
    let cli = ah_cli::try_parse_on_ah_main_stack([
        "ah",
        "editor",
        "launch",
        "emacs",
        "--sandboxed",
        "--dry-run",
        "--",
        "--quick",
        "README.md",
    ])
    .expect("ah parses the editor launch command line");

    let Some(ah_cli::Commands::Editor(editor_args)) = cli.command else {
        panic!("expected editor command");
    };
    let ah_cli::editor::EditorCommand::Launch(launch) = editor_args.command else {
        panic!("expected editor launch command");
    };
    assert_eq!(launch.editor, "emacs");
    assert!(launch.sandboxed);
    assert_eq!(launch.args, ["--quick", "README.md"]);
}
