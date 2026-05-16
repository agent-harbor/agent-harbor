// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use ah_cli::editor::{
    EditorInstallEmacsArgs, EditorInstallVscodeArgs, EmacsInstallMethod, EmacsMelpaChannel,
    VscodeMarketplace, build_emacs_install_plan, build_vscode_install_plan, install_emacs,
};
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
    let ah_cli::editor::EditorInstallTarget::Vscode(vscode) = install.target else {
        panic!("expected editor install vscode command");
    };

    assert_eq!(
        vscode.vsix_url,
        Some(Url::parse("file:///tmp/agent-harbor.vsix").expect("fixture URL"))
    );
    assert_eq!(vscode.code_binary, "code-fixture");
    assert!(vscode.no_launch);
    assert!(vscode.dry_run);
}

#[test]
fn editor_install_emacs_builds_melpa_plan() {
    let args = EditorInstallEmacsArgs {
        method: Some(EmacsInstallMethod::Melpa),
        melpa_channel: EmacsMelpaChannel::MelpaStable,
        melpa_url: Some(Url::parse("file:///tmp/melpa/").expect("MELPA fixture URL")),
        emacs_binary: "emacs-test".to_string(),
        config_path: Some("/tmp/ah-emacs/init.el".into()),
        install_dir: None,
        source_dir: None,
        doom_dir: None,
        spacemacs_file: None,
        spacemacs_layer_dir: None,
        dry_run: false,
        skip_package_install: true,
        force: false,
    };

    let plan = build_emacs_install_plan(&args).expect("Emacs install plan");

    assert_eq!(plan.method, EmacsInstallMethod::Melpa);
    assert_eq!(plan.melpa_channel, EmacsMelpaChannel::MelpaStable);
    assert_eq!(plan.melpa_url.as_str(), "file:///tmp/melpa/");
    assert_eq!(plan.emacs_binary, "emacs-test");
    assert_eq!(
        plan.config_path.as_deref(),
        Some(std::path::Path::new("/tmp/ah-emacs/init.el"))
    );
    assert!(plan.skip_package_install);
}

#[test]
fn editor_install_emacs_melpa_stable_uses_stable_archive_by_default() {
    let args = EditorInstallEmacsArgs {
        method: Some(EmacsInstallMethod::Melpa),
        melpa_channel: EmacsMelpaChannel::MelpaStable,
        melpa_url: None,
        emacs_binary: "emacs".to_string(),
        config_path: Some("/tmp/ah-emacs/init.el".into()),
        install_dir: None,
        source_dir: None,
        doom_dir: None,
        spacemacs_file: None,
        spacemacs_layer_dir: None,
        dry_run: false,
        skip_package_install: true,
        force: false,
    };

    let plan = build_emacs_install_plan(&args).expect("Emacs install plan");

    assert_eq!(plan.melpa_channel, EmacsMelpaChannel::MelpaStable);
    assert_eq!(
        plan.melpa_url.as_str(),
        "https://stable.melpa.org/packages/"
    );
}

#[test]
fn editor_install_emacs_builds_direct_clone_plan() {
    let args = EditorInstallEmacsArgs {
        method: Some(EmacsInstallMethod::DirectClone),
        melpa_channel: EmacsMelpaChannel::Melpa,
        melpa_url: None,
        emacs_binary: "emacs".to_string(),
        config_path: Some("/tmp/ah-emacs/init.el".into()),
        install_dir: Some("/tmp/ah-emacs/site-lisp/agent-harbor".into()),
        source_dir: Some("/repo/ide-plugins/emacs".into()),
        doom_dir: None,
        spacemacs_file: None,
        spacemacs_layer_dir: None,
        dry_run: false,
        skip_package_install: false,
        force: true,
    };

    let plan = build_emacs_install_plan(&args).expect("Emacs direct-clone plan");

    assert_eq!(plan.method, EmacsInstallMethod::DirectClone);
    assert_eq!(
        plan.install_dir.as_deref(),
        Some(std::path::Path::new("/tmp/ah-emacs/site-lisp/agent-harbor"))
    );
    assert_eq!(
        plan.source_dir.as_deref(),
        Some(std::path::Path::new("/repo/ide-plugins/emacs"))
    );
    assert!(plan.force);
}

#[test]
fn editor_install_emacs_cli_parses_modes() {
    let cli = ah_cli::Cli::parse_from([
        "ah",
        "editor",
        "install",
        "emacs",
        "--method",
        "doom",
        "--doom-dir",
        "/tmp/doom",
        "--dry-run",
    ]);

    let ah_cli::Commands::Editor(editor_args) = cli.command else {
        panic!("expected editor command");
    };
    let ah_cli::editor::EditorCommand::Install(install) = editor_args.command else {
        panic!("expected editor install command");
    };
    let ah_cli::editor::EditorInstallTarget::Emacs(emacs) = install.target else {
        panic!("expected editor install emacs command");
    };

    assert_eq!(emacs.method, Some(EmacsInstallMethod::Doom));
    assert_eq!(
        emacs.doom_dir.as_deref(),
        Some(std::path::Path::new("/tmp/doom"))
    );
    assert!(emacs.dry_run);
}

#[test]
fn editor_install_emacs_direct_clone_writes_files_and_init() {
    let temp = tempfile::tempdir().expect("tempdir");
    let args = EditorInstallEmacsArgs {
        method: Some(EmacsInstallMethod::DirectClone),
        melpa_channel: EmacsMelpaChannel::Melpa,
        melpa_url: None,
        emacs_binary: "emacs".to_string(),
        config_path: Some(temp.path().join("init.el")),
        install_dir: Some(temp.path().join("site-lisp").join("agent-harbor")),
        source_dir: Some(repo_root().join("ide-plugins").join("emacs")),
        doom_dir: None,
        spacemacs_file: None,
        spacemacs_layer_dir: None,
        dry_run: false,
        skip_package_install: false,
        force: true,
    };
    let plan = build_emacs_install_plan(&args).expect("direct clone plan");

    install_emacs(&plan).expect("direct clone install");

    assert!(plan.install_dir.as_ref().unwrap().join("agent-harbor.el").is_file());
    let init = std::fs::read_to_string(plan.config_path.as_ref().unwrap()).expect("init");
    assert!(init.contains("BEGIN Agent Harbor installer managed block"));
    assert!(init.contains("load-path"));
}

#[cfg(unix)]
#[test]
fn editor_install_emacs_refuses_nix_store_config_symlink() {
    let temp = tempfile::tempdir().expect("tempdir");
    let config_path = temp.path().join("init.el");
    std::os::unix::fs::symlink("/nix/store/agent-harbor-test-init.el", &config_path)
        .expect("nix-store symlink");
    let args = EditorInstallEmacsArgs {
        method: Some(EmacsInstallMethod::Melpa),
        melpa_channel: EmacsMelpaChannel::Melpa,
        melpa_url: None,
        emacs_binary: "emacs".to_string(),
        config_path: Some(config_path),
        install_dir: None,
        source_dir: None,
        doom_dir: None,
        spacemacs_file: None,
        spacemacs_layer_dir: None,
        dry_run: false,
        skip_package_install: true,
        force: false,
    };
    let plan = build_emacs_install_plan(&args).expect("MELPA plan");

    let err = install_emacs(&plan).expect_err("Nix-store config symlink must be rejected");

    assert!(
        err.to_string().contains("symlink into /nix/store"),
        "unexpected error: {err:#}"
    );
}

#[test]
fn editor_install_emacs_framework_modes_copy_artifacts() {
    let temp = tempfile::tempdir().expect("tempdir");
    let melpa_url = Url::parse("https://melpa.org/packages/").expect("MELPA URL");
    let doom_args = EditorInstallEmacsArgs {
        method: Some(EmacsInstallMethod::Doom),
        melpa_channel: EmacsMelpaChannel::Melpa,
        melpa_url: Some(melpa_url.clone()),
        emacs_binary: "emacs".to_string(),
        config_path: None,
        install_dir: None,
        source_dir: None,
        doom_dir: Some(temp.path().join("doom")),
        spacemacs_file: None,
        spacemacs_layer_dir: None,
        dry_run: false,
        skip_package_install: false,
        force: false,
    };
    let doom_plan = build_emacs_install_plan(&doom_args).expect("doom plan");
    install_emacs(&doom_plan).expect("doom install");
    assert!(doom_plan.doom_module_dir.as_ref().unwrap().join("packages.el").is_file());
    assert!(temp.path().join("doom").join("init.el").is_file());

    let spacemacs_args = EditorInstallEmacsArgs {
        method: Some(EmacsInstallMethod::Spacemacs),
        melpa_channel: EmacsMelpaChannel::Melpa,
        melpa_url: Some(melpa_url),
        emacs_binary: "emacs".to_string(),
        config_path: None,
        install_dir: None,
        source_dir: None,
        doom_dir: None,
        spacemacs_file: Some(temp.path().join(".spacemacs")),
        spacemacs_layer_dir: Some(temp.path().join("spacemacs-private").join("agent-harbor")),
        dry_run: false,
        skip_package_install: false,
        force: false,
    };
    let spacemacs_plan = build_emacs_install_plan(&spacemacs_args).expect("spacemacs plan");
    install_emacs(&spacemacs_plan).expect("spacemacs install");
    assert!(
        spacemacs_plan
            .spacemacs_layer_dir
            .as_ref()
            .unwrap()
            .join("packages.el")
            .is_file()
    );
    let dotfile =
        std::fs::read_to_string(spacemacs_plan.spacemacs_file.as_ref().unwrap()).expect("dotfile");
    assert!(dotfile.contains("dotspacemacs-configuration-layers"));
}

fn repo_root() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .expect("repo root")
        .to_path_buf()
}
