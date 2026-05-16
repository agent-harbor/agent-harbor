// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use ah_cli::editor::{EditorInstallVscodeArgs, VscodeMarketplace, build_vscode_install_plan};
use clap::Parser;
use url::Url;

#[test]
fn editor_install_vscode_builds_marketplace_plan() {
    let args = EditorInstallVscodeArgs {
        extension_version: Some("0.1.0".to_string()),
        marketplace: VscodeMarketplace::OpenVsx,
        vsix_url: None,
        code_binary: "code-test".to_string(),
        download_dir: Some(std::env::temp_dir().join("ah-editor-install-plan")),
        dry_run: false,
        no_launch: false,
        force: true,
    };

    let plan = build_vscode_install_plan(&args).expect("install plan");

    assert_eq!(plan.publisher, "agent-harbor");
    assert_eq!(plan.extension_name, "agent-harbor-vscode-extension");
    assert_eq!(plan.version, "0.1.0");
    assert_eq!(plan.marketplace, VscodeMarketplace::OpenVsx);
    assert_eq!(
        plan.vsix_url.as_str(),
        "https://open-vsx.org/api/agent-harbor/agent-harbor-vscode-extension/0.1.0/file/agent-harbor.agent-harbor-vscode-extension-0.1.0.vsix"
    );
    assert_eq!(plan.code_binary, "code-test");
    assert!(plan.install_args.iter().any(|arg| arg == "--force"));
    assert_eq!(plan.launch_args, ["--reuse-window"]);
}

#[test]
fn editor_install_vscode_cli_parses_fixture_url() {
    let cli = ah_cli::Cli::parse_from([
        "ah",
        "editor",
        "install",
        "vscode",
        "--vsix-url",
        "file:///tmp/agent-harbor.vsix",
        "--code-binary",
        "code-fixture",
        "--download-dir",
        "/tmp/agent-harbor-vscode-download",
        "--no-launch",
        "--dry-run",
    ]);

    let ah_cli::Commands::Editor(editor_args) = cli.command else {
        panic!("expected editor command");
    };
    let ah_cli::editor::EditorCommand::Install(install) = editor_args.command else {
        panic!("expected editor install command");
    };
    let ah_cli::editor::EditorInstallTarget::Vscode(vscode) = install.target;

    assert_eq!(
        vscode.vsix_url,
        Some(Url::parse("file:///tmp/agent-harbor.vsix").expect("fixture URL"))
    );
    assert_eq!(vscode.code_binary, "code-fixture");
    assert!(vscode.no_launch);
    assert!(vscode.dry_run);
}
