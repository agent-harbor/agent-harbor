// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Every test in this file wires up unix-only APIs (std::os::unix,
// PermissionsExt, UnixStream, tokio::net::UnixStream); nothing here
// runs on Windows in practice, so gate the whole test target on unix
// to keep the Windows workspace build green.
#![cfg(unix)]

#[path = "common/env_snapshot.rs"]
mod env_snapshot;

use ah_cli::editor::{
    EditorInstallEmacsArgs, EditorInstallVimArgs, EditorInstallVscodeArgs, EmacsInstallMethod,
    EmacsMelpaChannel, VimPluginManager, VscodeMarketplace, build_emacs_install_plan,
    build_vim_install_plan, build_vscode_install_plan, install_emacs, install_vim,
};
#[cfg(unix)]
use serial_test::serial;
use url::Url;

#[test]
#[serial_test::parallel(env)]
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
#[serial_test::parallel(env)]
fn editor_install_vscode_cli_parses_fixture_url() {
    let cli = ah_cli::try_parse_on_ah_main_stack([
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
    ])
    .expect("ah parses the editor command line");

    let Some(ah_cli::Commands::Editor(editor_args)) = cli.command else {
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
#[serial_test::parallel(env)]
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
#[serial_test::parallel(env)]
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
#[serial_test::parallel(env)]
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
#[serial_test::parallel(env)]
fn editor_install_emacs_cli_parses_modes() {
    let cli = ah_cli::try_parse_on_ah_main_stack([
        "ah",
        "editor",
        "install",
        "emacs",
        "--method",
        "doom",
        "--doom-dir",
        "/tmp/doom",
        "--dry-run",
    ])
    .expect("ah parses the editor command line");

    let Some(ah_cli::Commands::Editor(editor_args)) = cli.command else {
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
#[serial_test::parallel(env)]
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
#[serial_test::parallel(env)]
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

#[cfg(unix)]
#[test]
#[serial(env)]
fn editor_install_emacs_melpa_package_install_has_bounded_timeout() {
    let _env = env_snapshot::EnvSnapshot::take();
    use std::ffi::OsString;
    use std::time::{Duration, Instant};

    struct EnvVarGuard {
        key: &'static str,
        original: Option<OsString>,
    }

    impl EnvVarGuard {
        fn set(key: &'static str, value: &str) -> Self {
            let original = std::env::var_os(key);
            std::env::set_var(key, value);
            Self { key, original }
        }
    }

    impl Drop for EnvVarGuard {
        fn drop(&mut self) {
            match &self.original {
                Some(value) => std::env::set_var(self.key, value),
                None => std::env::remove_var(self.key),
            }
        }
    }

    let temp = tempfile::tempdir().expect("tempdir");
    let fake_emacs = temp.path().join("fake-emacs");
    // `install_emacs` below executes the script at once. Written with
    // `write_executable`, no process (this one or a child another test
    // thread forks) holds a writable descriptor of it, which would make
    // execve(2) fail with ETXTBSY ("Text file busy", os error 26).
    ah_test_process_tree::write_executable(&fake_emacs, "#!/bin/sh\nexec sleep 30\n\n")
        .expect("write fake emacs");

    let args = EditorInstallEmacsArgs {
        method: Some(EmacsInstallMethod::Melpa),
        melpa_channel: EmacsMelpaChannel::Melpa,
        melpa_url: Some(Url::parse("file:///tmp/melpa/").expect("MELPA fixture URL")),
        emacs_binary: fake_emacs.to_string_lossy().into_owned(),
        config_path: Some(temp.path().join("init.el")),
        install_dir: None,
        source_dir: None,
        doom_dir: None,
        spacemacs_file: None,
        spacemacs_layer_dir: None,
        dry_run: false,
        skip_package_install: false,
        force: false,
    };
    let plan = build_emacs_install_plan(&args).expect("MELPA plan");

    let _timeout_guard = EnvVarGuard::set("AH_EMACS_PACKAGE_INSTALL_TIMEOUT_SECS", "1");
    let started = Instant::now();
    let err = install_emacs(&plan).expect_err("hung Emacs package install should time out");

    assert!(
        started.elapsed() < Duration::from_secs(10),
        "installer must bound hung Emacs package installs"
    );
    assert!(
        err.to_string().contains("timed out"),
        "unexpected error: {err:#}"
    );
}

#[test]
#[serial_test::parallel(env)]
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

#[test]
#[serial_test::parallel(env)]
fn editor_install_vim_detects_lazy_and_writes_managed_block() {
    let temp = tempfile::tempdir().expect("tempdir");
    let init = temp.path().join("init.lua");
    std::fs::write(
        &init,
        r#"-- fixture lazy.nvim setup
require("lazy").setup({})
"#,
    )
    .expect("write init");
    let args = EditorInstallVimArgs {
        manager: None,
        config_path: Some(init.clone()),
        plugin_dir: Some(repo_root().join("ide-plugins").join("nvim")),
        install_dir: None,
        dry_run: false,
        force: true,
    };
    let plan = build_vim_install_plan(&args).expect("Vim install plan");

    assert_eq!(plan.detected_manager, Some(VimPluginManager::Lazy));
    assert_eq!(plan.manager, VimPluginManager::Lazy);

    install_vim(&plan).expect("Vim install");
    install_vim(&plan).expect("idempotent Vim install");

    let contents = std::fs::read_to_string(&init).expect("read init");
    assert_eq!(
        contents.matches("BEGIN Agent Harbor Vim installer managed block").count(),
        1
    );
    assert!(contents.contains("lazy.nvim spec"));
    assert!(contents.contains("vim.opt.runtimepath:prepend"));
    assert!(contents.contains("require(\"agent-harbor\").setup"));
}

#[test]
#[serial_test::parallel(env)]
fn editor_install_vim_cli_parses_manager_config_plugin_dir() {
    let cli = ah_cli::try_parse_on_ah_main_stack([
        "ah",
        "editor",
        "install",
        "vim",
        "--manager",
        "vim-plug",
        "--config",
        "/tmp/ah-vim/init.vim",
        "--plugin-dir",
        "/repo/ide-plugins/nvim",
        "--force",
        "--dry-run",
    ])
    .expect("ah parses the editor command line");

    let Some(ah_cli::Commands::Editor(editor_args)) = cli.command else {
        panic!("expected editor command");
    };
    let ah_cli::editor::EditorCommand::Install(install) = editor_args.command else {
        panic!("expected editor install command");
    };
    let ah_cli::editor::EditorInstallTarget::Vim(vim) = install.target else {
        panic!("expected editor install vim command");
    };

    assert_eq!(vim.manager, Some(VimPluginManager::VimPlug));
    assert_eq!(
        vim.config_path.as_deref(),
        Some(std::path::Path::new("/tmp/ah-vim/init.vim"))
    );
    assert_eq!(
        vim.plugin_dir.as_deref(),
        Some(std::path::Path::new("/repo/ide-plugins/nvim"))
    );
    assert!(vim.force);
    assert!(vim.dry_run);
}

#[test]
#[serial_test::parallel(env)]
fn editor_install_vim_detects_packer_and_vim_plug_configs() {
    let temp = tempfile::tempdir().expect("tempdir");
    let plugin_dir = repo_root().join("ide-plugins").join("nvim");

    let packer_init = temp.path().join("packer-init.lua");
    std::fs::write(
        &packer_init,
        r#"require("packer").startup(function(use) end)"#,
    )
    .expect("write packer init");
    let packer_plan = build_vim_install_plan(&EditorInstallVimArgs {
        manager: None,
        config_path: Some(packer_init),
        plugin_dir: Some(plugin_dir.clone()),
        install_dir: None,
        dry_run: false,
        force: true,
    })
    .expect("packer plan");
    assert_eq!(packer_plan.detected_manager, Some(VimPluginManager::Packer));
    assert_eq!(packer_plan.manager, VimPluginManager::Packer);

    let vim_plug_init = temp.path().join("init.vim");
    std::fs::write(
        &vim_plug_init,
        r#"call plug#begin('~/.vim/plugged')
Plug 'tpope/vim-fugitive'
call plug#end()
"#,
    )
    .expect("write vim-plug init");
    let vim_plug_plan = build_vim_install_plan(&EditorInstallVimArgs {
        manager: None,
        config_path: Some(vim_plug_init),
        plugin_dir: Some(plugin_dir),
        install_dir: None,
        dry_run: false,
        force: true,
    })
    .expect("vim-plug plan");
    assert_eq!(
        vim_plug_plan.detected_manager,
        Some(VimPluginManager::VimPlug)
    );
    assert_eq!(vim_plug_plan.manager, VimPluginManager::VimPlug);
}

#[test]
#[serial_test::parallel(env)]
fn editor_install_vim_wraps_lua_manager_snippet_for_init_vim() {
    let temp = tempfile::tempdir().expect("tempdir");
    let init = temp.path().join("init.vim");
    std::fs::write(
        &init,
        r#"" lazy.nvim can be bootstrapped from Vimscript configs too.
lua require("lazy").setup({})
"#,
    )
    .expect("write init.vim");
    let args = EditorInstallVimArgs {
        manager: None,
        config_path: Some(init.clone()),
        plugin_dir: Some(repo_root().join("ide-plugins").join("nvim")),
        install_dir: None,
        dry_run: false,
        force: true,
    };
    let plan = build_vim_install_plan(&args).expect("Vim install plan");

    assert_eq!(plan.detected_manager, Some(VimPluginManager::Lazy));
    assert_eq!(plan.manager, VimPluginManager::Lazy);

    install_vim(&plan).expect("Vim install");

    let contents = std::fs::read_to_string(&init).expect("read init.vim");
    assert!(contents.contains("\" BEGIN Agent Harbor Vim installer managed block"));
    assert!(contents.contains("lua << EOF\n-- lazy.nvim spec:"));
    assert!(contents.contains("vim.opt.runtimepath:prepend"));
    assert!(contents.contains("\nEOF\n\" END Agent Harbor Vim installer managed block"));
    assert!(!contents.contains("-- BEGIN Agent Harbor Vim installer managed block"));
}

#[test]
#[serial_test::parallel(env)]
fn editor_install_vim_native_pack_copies_plugin_when_no_manager_detected() {
    let temp = tempfile::tempdir().expect("tempdir");
    let init = temp.path().join("init.lua");
    std::fs::write(&init, "-- no plugin manager here\n").expect("write init");
    let install_dir = temp.path().join("site").join("pack").join("agent-harbor.nvim");
    let args = EditorInstallVimArgs {
        manager: None,
        config_path: Some(init),
        plugin_dir: Some(repo_root().join("ide-plugins").join("nvim")),
        install_dir: Some(install_dir.clone()),
        dry_run: false,
        force: true,
    };
    let plan = build_vim_install_plan(&args).expect("native pack plan");

    assert_eq!(plan.detected_manager, None);
    assert_eq!(plan.manager, VimPluginManager::NativePack);

    install_vim(&plan).expect("native pack install");

    assert!(install_dir.join("lua").join("agent-harbor").join("init.lua").is_file());
    assert!(install_dir.join("plugin").join("agent_harbor.vim").is_file());
}

#[cfg(unix)]
#[test]
#[serial_test::parallel(env)]
fn editor_install_vim_refuses_nix_store_config_symlink() {
    let temp = tempfile::tempdir().expect("tempdir");
    let config_path = temp.path().join("init.lua");
    std::os::unix::fs::symlink("/nix/store/agent-harbor-test-init.lua", &config_path)
        .expect("nix-store symlink");
    let args = EditorInstallVimArgs {
        manager: Some(VimPluginManager::Lazy),
        config_path: Some(config_path),
        plugin_dir: Some(repo_root().join("ide-plugins").join("nvim")),
        install_dir: None,
        dry_run: false,
        force: true,
    };
    let plan = build_vim_install_plan(&args).expect("Vim plan");

    let err = install_vim(&plan).expect_err("Nix-store config symlink must be rejected");

    assert!(
        err.to_string().contains("symlink into /nix/store"),
        "unexpected error: {err:#}"
    );
}

fn repo_root() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .expect("repo root")
        .to_path_buf()
}
