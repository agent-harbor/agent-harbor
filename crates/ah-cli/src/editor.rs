// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Editor launch helpers for Agent Harbor editor integrations.
//!
//! `ah editor launch` intentionally proves only command construction and
//! process environment setup.  OS-level editor retarget is retired as a
//! supported workflow; BranchFS and real branch paths handle editor focus.

use ah_process_output::ReliableWaitWithOutput;
use std::collections::BTreeMap;
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use clap::{Args, Subcommand, ValueEnum};
use serde::{Deserialize, Serialize};
use url::Url;
use wait_timeout::ChildExt;

const VSCODE_EXTENSION_MANIFEST: &str = include_str!("../../../ide-plugins/vscode/package.json");
const EMACS_PACKAGE_NAME: &str = "agent-harbor";
const EMACS_INSTALL_BEGIN: &str = ";;; BEGIN Agent Harbor installer managed block";
const EMACS_INSTALL_END: &str = ";;; END Agent Harbor installer managed block";
const VIM_INSTALL_BEGIN: &str = "BEGIN Agent Harbor Vim installer managed block";
const VIM_INSTALL_END: &str = "END Agent Harbor Vim installer managed block";
const VIM_PLUGIN_NAME: &str = "agent-harbor.nvim";
const DEFAULT_EMACS_PACKAGE_INSTALL_TIMEOUT: Duration = Duration::from_secs(120);
const EMACS_PACKAGE_INSTALL_TIMEOUT_ENV: &str = "AH_EMACS_PACKAGE_INSTALL_TIMEOUT_SECS";
#[cfg(unix)]
const SIGKILL: i32 = 9;

#[cfg(unix)]
unsafe extern "C" {
    fn kill(pid: i32, sig: i32) -> i32;
}

#[derive(Debug, Clone, Args)]
pub struct EditorArgs {
    #[command(subcommand)]
    pub command: EditorCommand,
}

#[derive(Debug, Clone, Subcommand)]
pub enum EditorCommand {
    /// Launch an editor with Agent Harbor integration environment variables.
    Launch(EditorLaunchArgs),
    /// Install Agent Harbor editor integrations.
    Install(EditorInstallArgs),
}

#[derive(Debug, Clone, Args)]
pub struct EditorLaunchArgs {
    /// Editor to launch: emacs, neovim, nvim, or vim.
    pub editor: String,
    /// Mark the editor process as Agent Harbor sandboxed mode.
    #[arg(long)]
    pub sandboxed: bool,
    /// Working directory for the editor process.
    #[arg(long)]
    pub cwd: Option<PathBuf>,
    /// Daemon REST endpoint to pass as AH_DAEMON_URL.
    #[arg(long)]
    pub daemon_url: Option<String>,
    /// Daemon PID file to pass as AH_DAEMON_PID_FILE.
    #[arg(long)]
    pub daemon_pid_file: Option<PathBuf>,
    /// WebUI PID file to pass as AH_WEBUI_PID_FILE.
    #[arg(long)]
    pub webui_pid_file: Option<PathBuf>,
    /// Print structured command/preflight evidence instead of spawning.
    #[arg(long)]
    pub dry_run: bool,
    /// Arguments passed through to the editor.
    #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
    pub args: Vec<String>,
}

#[derive(Debug, Clone, Args)]
pub struct EditorInstallArgs {
    #[command(subcommand)]
    pub target: EditorInstallTarget,
}

#[derive(Debug, Clone, Subcommand)]
pub enum EditorInstallTarget {
    /// Install the Agent Harbor VS Code extension.
    Vscode(EditorInstallVscodeArgs),
    /// Install the Agent Harbor Emacs package.
    Emacs(EditorInstallEmacsArgs),
    /// Install the Agent Harbor Vim/Neovim plugin.
    Vim(EditorInstallVimArgs),
}

#[derive(Debug, Clone, Args)]
pub struct EditorInstallVscodeArgs {
    /// Extension version to install. Defaults to the repo's VS Code extension manifest version.
    #[arg(long = "extension-version")]
    pub extension_version: Option<String>,
    /// Marketplace used to construct the VSIX download URL when --vsix-url is not supplied.
    #[arg(long, value_enum, default_value_t = VscodeMarketplace::VisualStudio)]
    pub marketplace: VscodeMarketplace,
    /// Explicit VSIX URL for fixture, mirror, or offline installs. Supports file://, http://, and https://.
    #[arg(long)]
    pub vsix_url: Option<Url>,
    /// VS Code CLI binary used for install and launch.
    #[arg(long, env = "AH_VSCODE_CODE_BINARY", default_value = "code")]
    pub code_binary: String,
    /// Directory where the VSIX should be downloaded before installation.
    #[arg(long)]
    pub download_dir: Option<PathBuf>,
    /// Print the resolved install plan without downloading, installing, or launching VS Code.
    #[arg(long)]
    pub dry_run: bool,
    /// Do not launch VS Code after installing the extension.
    #[arg(long)]
    pub no_launch: bool,
    /// Pass --force to code --install-extension.
    #[arg(long)]
    pub force: bool,
}

#[derive(Debug, Clone, Args)]
pub struct EditorInstallEmacsArgs {
    /// Installation method. Prompts interactively when omitted on a TTY.
    #[arg(long, value_enum)]
    pub method: Option<EmacsInstallMethod>,
    /// Package archive channel used by the MELPA method.
    #[arg(long, value_enum, default_value_t = EmacsMelpaChannel::Melpa)]
    pub melpa_channel: EmacsMelpaChannel,
    /// Package archive URL used by the MELPA method. Supports file:// mirrors for tests.
    #[arg(long)]
    pub melpa_url: Option<Url>,
    /// Emacs binary used to install or verify package.el packages.
    #[arg(long, env = "AH_EMACS_BINARY", default_value = "emacs")]
    pub emacs_binary: String,
    /// Emacs init file to update for MELPA and direct-clone installs.
    #[arg(long)]
    pub config_path: Option<PathBuf>,
    /// Directory where direct-clone installs copy the Emacs Lisp files.
    #[arg(long)]
    pub install_dir: Option<PathBuf>,
    /// Local Agent Harbor Emacs Lisp source directory for direct-clone installs.
    #[arg(long)]
    pub source_dir: Option<PathBuf>,
    /// Doom configuration directory. Defaults to $DOOMDIR or ~/.doom.d.
    #[arg(long)]
    pub doom_dir: Option<PathBuf>,
    /// Spacemacs dotfile path. Defaults to ~/.spacemacs.
    #[arg(long)]
    pub spacemacs_file: Option<PathBuf>,
    /// Spacemacs layer install directory. Defaults to ~/.emacs.d/private/agent-harbor.
    #[arg(long)]
    pub spacemacs_layer_dir: Option<PathBuf>,
    /// Print the resolved install plan without writing files or invoking Emacs.
    #[arg(long)]
    pub dry_run: bool,
    /// Skip the package.el install command after writing MELPA config.
    #[arg(long)]
    pub skip_package_install: bool,
    /// Replace existing direct-clone files.
    #[arg(long)]
    pub force: bool,
}

#[derive(Debug, Clone, Args)]
pub struct EditorInstallVimArgs {
    /// Plugin manager to update. Omit to auto-detect lazy.nvim, packer.nvim, or vim-plug.
    #[arg(long, value_enum)]
    pub manager: Option<VimPluginManager>,
    /// Vim/Neovim config file to update. Defaults to common Neovim/Vim config paths.
    #[arg(long = "config", alias = "config-path")]
    pub config_path: Option<PathBuf>,
    /// Local Agent Harbor Vim plugin directory to reference or copy.
    #[arg(long)]
    pub plugin_dir: Option<PathBuf>,
    /// Native package install directory used when no plugin manager is detected.
    #[arg(long)]
    pub install_dir: Option<PathBuf>,
    /// Print the resolved install plan without writing files.
    #[arg(long)]
    pub dry_run: bool,
    /// Confirm config writes/copies noninteractively and overwrite native-pack files.
    #[arg(long)]
    pub force: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EditorLaunchPlan {
    pub requested_editor: String,
    pub editor: SupportedEditor,
    pub binary: String,
    pub cwd: PathBuf,
    pub args: Vec<String>,
    pub sandboxed: bool,
    pub env: BTreeMap<String, String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub struct VscodeInstallPlan {
    pub publisher: String,
    pub extension_name: String,
    pub version: String,
    pub marketplace: VscodeMarketplace,
    pub vsix_url: Url,
    pub download_path: PathBuf,
    pub code_binary: String,
    pub install_args: Vec<String>,
    pub launch_args: Vec<String>,
    pub launch_after_install: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub struct EmacsInstallPlan {
    pub method: EmacsInstallMethod,
    pub melpa_channel: EmacsMelpaChannel,
    pub melpa_url: Url,
    pub emacs_binary: String,
    pub config_path: Option<PathBuf>,
    pub install_dir: Option<PathBuf>,
    pub source_dir: Option<PathBuf>,
    pub doom_dir: Option<PathBuf>,
    pub doom_module_dir: Option<PathBuf>,
    pub spacemacs_file: Option<PathBuf>,
    pub spacemacs_layer_dir: Option<PathBuf>,
    pub skip_package_install: bool,
    pub force: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub struct VimInstallPlan {
    pub manager: VimPluginManager,
    pub detected_manager: Option<VimPluginManager>,
    pub config_path: Option<PathBuf>,
    pub plugin_dir: PathBuf,
    pub install_dir: Option<PathBuf>,
    pub force: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ValueEnum)]
#[serde(rename_all = "kebab-case")]
#[value(rename_all = "kebab-case")]
pub enum VscodeMarketplace {
    VisualStudio,
    OpenVsx,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ValueEnum)]
#[serde(rename_all = "kebab-case")]
#[value(rename_all = "kebab-case")]
pub enum EmacsInstallMethod {
    Melpa,
    Doom,
    Spacemacs,
    DirectClone,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ValueEnum)]
#[serde(rename_all = "kebab-case")]
#[value(rename_all = "kebab-case")]
pub enum EmacsMelpaChannel {
    Melpa,
    MelpaStable,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ValueEnum)]
#[serde(rename_all = "kebab-case")]
#[value(rename_all = "kebab-case")]
pub enum VimPluginManager {
    Lazy,
    Packer,
    VimPlug,
    NativePack,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum SupportedEditor {
    Emacs,
    Neovim,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct EditorLaunchDryRun<'a> {
    requested_editor: &'a str,
    editor: SupportedEditor,
    binary: &'a str,
    cwd: String,
    args: &'a [String],
    sandboxed: bool,
    env: &'a BTreeMap<String, String>,
    preflight: EditorLaunchPreflight,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct EditorLaunchPreflight {
    platform: &'static str,
    os_sandbox_requested: bool,
    os_sandbox_established: bool,
    status: &'static str,
    message: &'static str,
}

#[derive(Debug, Deserialize)]
struct VscodeExtensionManifest {
    name: String,
    publisher: String,
    version: String,
}

impl EditorArgs {
    pub async fn run(self) -> Result<()> {
        match self.command {
            EditorCommand::Launch(args) => args.run(),
            EditorCommand::Install(args) => args.run().await,
        }
    }
}

impl EditorLaunchArgs {
    fn run(self) -> Result<()> {
        let plan = build_launch_plan(&self)?;
        if self.dry_run {
            let evidence = dry_run_evidence(&plan);
            write_stdout_line(&serde_json::to_string_pretty(&evidence)?)?;
            return Ok(());
        }

        let mut command = Command::new(&plan.binary);
        command.current_dir(&plan.cwd).args(&plan.args).envs(&plan.env);
        let status = command.status().with_context(|| format!("launching {}", plan.binary))?;
        if status.success() {
            Ok(())
        } else {
            bail!("editor process exited with {status}");
        }
    }
}

impl EditorInstallArgs {
    async fn run(self) -> Result<()> {
        match self.target {
            EditorInstallTarget::Vscode(args) => args.run().await,
            EditorInstallTarget::Emacs(args) => args.run(),
            EditorInstallTarget::Vim(args) => args.run(),
        }
    }
}

impl EditorInstallVscodeArgs {
    async fn run(self) -> Result<()> {
        let plan = build_vscode_install_plan(&self)?;
        if self.dry_run {
            write_stdout_line(&serde_json::to_string_pretty(&plan)?)?;
            return Ok(());
        }

        install_vscode_extension(&plan).await
    }
}

impl EditorInstallEmacsArgs {
    fn run(self) -> Result<()> {
        let plan = build_emacs_install_plan(&self)?;
        if self.dry_run {
            write_stdout_line(&serde_json::to_string_pretty(&plan)?)?;
            return Ok(());
        }

        install_emacs(&plan)
    }
}

impl EditorInstallVimArgs {
    fn run(self) -> Result<()> {
        let plan = build_vim_install_plan(&self)?;
        if self.dry_run {
            write_stdout_line(&serde_json::to_string_pretty(&plan)?)?;
            return Ok(());
        }

        install_vim(&plan)
    }
}

fn write_stdout_line(text: &str) -> Result<()> {
    let mut stdout = std::io::stdout().lock();
    stdout.write_all(text.as_bytes()).context("failed to write stdout")?;
    stdout.write_all(b"\n").context("failed to write stdout")
}

pub fn build_vscode_install_plan(args: &EditorInstallVscodeArgs) -> Result<VscodeInstallPlan> {
    let manifest: VscodeExtensionManifest = serde_json::from_str(VSCODE_EXTENSION_MANIFEST)
        .context("parsing embedded VS Code extension manifest")?;
    let version = args
        .extension_version
        .clone()
        .or_else(|| std::env::var("AH_VSCODE_EXTENSION_VERSION").ok())
        .unwrap_or(manifest.version);
    validate_extension_version(&version)?;

    let vsix_url = match &args.vsix_url {
        Some(url) => url.clone(),
        None => marketplace_vsix_url(
            args.marketplace,
            &manifest.publisher,
            &manifest.name,
            &version,
        )?,
    };
    validate_vsix_url(&vsix_url)?;

    let download_dir = args.download_dir.clone().unwrap_or_else(std::env::temp_dir);
    let download_path = download_dir.join(format!(
        "{}.{}-{}.vsix",
        manifest.publisher, manifest.name, version
    ));
    let mut install_args = vec![
        "--install-extension".to_string(),
        download_path.to_string_lossy().into_owned(),
    ];
    if args.force {
        install_args.push("--force".to_string());
    }
    let launch_after_install = !args.no_launch;
    let launch_args = if launch_after_install {
        vec!["--reuse-window".to_string()]
    } else {
        Vec::new()
    };

    Ok(VscodeInstallPlan {
        publisher: manifest.publisher,
        extension_name: manifest.name,
        version,
        marketplace: args.marketplace,
        vsix_url,
        download_path,
        code_binary: args.code_binary.clone(),
        install_args,
        launch_args,
        launch_after_install,
    })
}

pub fn build_emacs_install_plan(args: &EditorInstallEmacsArgs) -> Result<EmacsInstallPlan> {
    let method = match args.method {
        Some(method) => method,
        None => prompt_for_emacs_method()?,
    };

    let melpa_url = args
        .melpa_url
        .clone()
        .unwrap_or_else(|| default_emacs_melpa_url(args.melpa_channel));
    validate_emacs_archive_url(&melpa_url)?;

    let home = home_dir()?;
    let config_path = match method {
        EmacsInstallMethod::Melpa | EmacsInstallMethod::DirectClone => Some(
            args.config_path
                .clone()
                .unwrap_or_else(|| home.join(".emacs.d").join("init.el")),
        ),
        EmacsInstallMethod::Doom | EmacsInstallMethod::Spacemacs => args.config_path.clone(),
    };
    let doom_dir = if method == EmacsInstallMethod::Doom {
        Some(
            args.doom_dir
                .clone()
                .or_else(|| std::env::var_os("DOOMDIR").map(PathBuf::from))
                .unwrap_or_else(|| home.join(".doom.d")),
        )
    } else {
        None
    };
    let doom_module_dir = doom_dir
        .as_ref()
        .map(|dir| dir.join("modules").join("tools").join(EMACS_PACKAGE_NAME));
    let spacemacs_file = if method == EmacsInstallMethod::Spacemacs {
        Some(args.spacemacs_file.clone().unwrap_or_else(|| home.join(".spacemacs")))
    } else {
        None
    };
    let spacemacs_layer_dir = if method == EmacsInstallMethod::Spacemacs {
        Some(
            args.spacemacs_layer_dir
                .clone()
                .unwrap_or_else(|| home.join(".emacs.d").join("private").join(EMACS_PACKAGE_NAME)),
        )
    } else {
        None
    };
    let install_dir =
        if method == EmacsInstallMethod::DirectClone {
            Some(args.install_dir.clone().unwrap_or_else(|| {
                home.join(".emacs.d").join("site-lisp").join(EMACS_PACKAGE_NAME)
            }))
        } else {
            args.install_dir.clone()
        };
    let source_dir = if method == EmacsInstallMethod::DirectClone {
        Some(args.source_dir.clone().unwrap_or_else(default_emacs_source_dir))
    } else {
        args.source_dir.clone()
    };

    Ok(EmacsInstallPlan {
        method,
        melpa_channel: args.melpa_channel,
        melpa_url,
        emacs_binary: args.emacs_binary.clone(),
        config_path,
        install_dir,
        source_dir,
        doom_dir,
        doom_module_dir,
        spacemacs_file,
        spacemacs_layer_dir,
        skip_package_install: args.skip_package_install,
        force: args.force,
    })
}

pub fn build_vim_install_plan(args: &EditorInstallVimArgs) -> Result<VimInstallPlan> {
    let plugin_dir = args.plugin_dir.clone().unwrap_or_else(default_vim_source_dir);
    if !plugin_dir.is_dir() {
        bail!(
            "Vim plugin directory does not exist: {}",
            plugin_dir.display()
        );
    }

    let config_path = args.config_path.clone().or_else(discover_vim_config_path);
    let detected_manager = match &config_path {
        Some(path) => detect_vim_plugin_manager(path)?,
        None => None,
    };
    let manager = args.manager.or(detected_manager).unwrap_or(VimPluginManager::NativePack);
    let config_path = match manager {
        VimPluginManager::Lazy | VimPluginManager::Packer | VimPluginManager::VimPlug => {
            Some(config_path.unwrap_or_else(|| default_vim_config_path_for_manager(manager)))
        }
        VimPluginManager::NativePack => config_path,
    };
    let install_dir = if manager == VimPluginManager::NativePack {
        Some(args.install_dir.clone().unwrap_or_else(default_vim_pack_install_dir))
    } else {
        args.install_dir.clone()
    };

    Ok(VimInstallPlan {
        manager,
        detected_manager,
        config_path,
        plugin_dir,
        install_dir,
        force: args.force,
    })
}

pub fn install_vim(plan: &VimInstallPlan) -> Result<()> {
    match plan.manager {
        VimPluginManager::Lazy | VimPluginManager::Packer | VimPluginManager::VimPlug => {
            let config_path =
                plan.config_path.as_ref().context("Vim install config path missing")?;
            confirm_install(
                plan.force,
                &format!(
                    "Update {} for {}?",
                    config_path.display(),
                    plan.manager.display_name()
                ),
            )?;
            append_vim_managed_config_block(
                config_path,
                &vim_manager_init_snippet(config_path, plan.manager, &plan.plugin_dir),
            )
        }
        VimPluginManager::NativePack => {
            let install_dir =
                plan.install_dir.as_ref().context("native Vim package install dir missing")?;
            confirm_install(
                plan.force,
                &format!(
                    "Copy {} into {}?",
                    plan.plugin_dir.display(),
                    install_dir.display()
                ),
            )?;
            copy_tree(&plan.plugin_dir, install_dir, plan.force)
        }
    }
}

pub fn install_emacs(plan: &EmacsInstallPlan) -> Result<()> {
    match plan.method {
        EmacsInstallMethod::Melpa => install_emacs_melpa(plan),
        EmacsInstallMethod::Doom => install_emacs_doom(plan),
        EmacsInstallMethod::Spacemacs => install_emacs_spacemacs(plan),
        EmacsInstallMethod::DirectClone => install_emacs_direct_clone(plan),
    }
}

fn install_emacs_melpa(plan: &EmacsInstallPlan) -> Result<()> {
    let config_path = plan.config_path.as_ref().context("MELPA config path missing")?;
    append_managed_config_block(config_path, &melpa_init_snippet(plan))?;
    if !plan.skip_package_install {
        run_emacs_package_install(plan)?;
    }
    Ok(())
}

fn install_emacs_direct_clone(plan: &EmacsInstallPlan) -> Result<()> {
    let source_dir = plan.source_dir.as_ref().context("direct-clone source dir missing")?;
    let install_dir = plan.install_dir.as_ref().context("direct-clone install dir missing")?;
    copy_emacs_lisp_files(source_dir, install_dir, plan.force)?;
    let config_path = plan.config_path.as_ref().context("direct-clone config path missing")?;
    append_managed_config_block(config_path, &direct_clone_init_snippet(install_dir))?;
    Ok(())
}

fn install_emacs_doom(plan: &EmacsInstallPlan) -> Result<()> {
    let module_dir = plan.doom_module_dir.as_ref().context("Doom module dir missing")?;
    copy_tree(&default_doom_module_source_dir(), module_dir, true)?;
    let doom_dir = plan.doom_dir.as_ref().context("Doom dir missing")?;
    let init_path = plan.config_path.clone().unwrap_or_else(|| doom_dir.join("init.el"));
    append_managed_config_block(&init_path, &doom_init_snippet(module_dir))?;
    Ok(())
}

fn install_emacs_spacemacs(plan: &EmacsInstallPlan) -> Result<()> {
    let layer_dir = plan.spacemacs_layer_dir.as_ref().context("Spacemacs layer dir missing")?;
    copy_tree(&default_spacemacs_layer_source_dir(), layer_dir, true)?;
    let spacemacs_file = plan.spacemacs_file.as_ref().context("Spacemacs dotfile path missing")?;
    append_managed_config_block(spacemacs_file, &spacemacs_init_snippet(layer_dir))?;
    Ok(())
}

fn run_emacs_package_install(plan: &EmacsInstallPlan) -> Result<()> {
    let archive_name = plan.melpa_channel.archive_name();
    let archive_location = escape_elisp_string(&emacs_package_archive_location(&plan.melpa_url)?);
    let expression = format!(
        r#"(progn
  (require 'package)
  (setq package-check-signature nil)
  (setq package-archives '(("{}" . "{}")))
  (package-initialize)
  (package-refresh-contents)
  (unless (package-installed-p '{})
    (package-install '{})))"#,
        archive_name, archive_location, EMACS_PACKAGE_NAME, EMACS_PACKAGE_NAME
    );
    let output = run_emacs_package_install_command(plan, expression)?;
    if output.status.success() {
        Ok(())
    } else {
        bail!(
            "{} failed while installing {}; status: {}\nstdout:\n{}\nstderr:\n{}",
            plan.emacs_binary,
            EMACS_PACKAGE_NAME,
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

fn run_emacs_package_install_command(
    plan: &EmacsInstallPlan,
    expression: String,
) -> Result<Output> {
    let timeout = emacs_package_install_timeout();
    let mut command = Command::new(&plan.emacs_binary);
    command
        .arg("--quick")
        .arg("--batch")
        .arg("--eval")
        .arg(expression)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    configure_package_install_process_group(&mut command);
    let mut child = command
        .spawn()
        .with_context(|| format!("starting {} package install", plan.emacs_binary))?;

    match child
        .wait_timeout(timeout)
        .with_context(|| format!("waiting for {} package install", plan.emacs_binary))?
    {
        Some(_) => child
            .reliable_wait_with_output()
            .with_context(|| format!("collecting {} package install output", plan.emacs_binary)),
        None => {
            kill_package_install_process_group(&mut child);
            let output = child.reliable_wait_with_output().with_context(|| {
                format!(
                    "collecting timed-out {} package install output",
                    plan.emacs_binary
                )
            })?;
            bail!(
                "{} timed out after {}s while installing {}\nstdout:\n{}\nstderr:\n{}",
                plan.emacs_binary,
                timeout.as_secs(),
                EMACS_PACKAGE_NAME,
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
        }
    }
}

#[cfg(unix)]
fn configure_package_install_process_group(command: &mut Command) {
    use std::os::unix::process::CommandExt;

    command.process_group(0);
}

#[cfg(not(unix))]
fn configure_package_install_process_group(_command: &mut Command) {}

#[cfg(unix)]
fn kill_package_install_process_group(child: &mut Child) {
    let process_group_id = -(child.id() as i32);
    // SAFETY: the installer child is spawned with `process_group(0)`, making
    // its pid the process-group id. Killing the group prevents grandchildren
    // from surviving a package-install timeout or keeping captured pipes open.
    unsafe {
        let _ = kill(process_group_id, SIGKILL);
    }
    let _ = child.kill();
}

#[cfg(not(unix))]
fn kill_package_install_process_group(child: &mut Child) {
    let _ = child.kill();
}

fn emacs_package_install_timeout() -> Duration {
    std::env::var(EMACS_PACKAGE_INSTALL_TIMEOUT_ENV)
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
        .filter(|seconds| *seconds > 0)
        .map(Duration::from_secs)
        .unwrap_or(DEFAULT_EMACS_PACKAGE_INSTALL_TIMEOUT)
}

pub async fn install_vscode_extension(plan: &VscodeInstallPlan) -> Result<()> {
    download_vsix(&plan.vsix_url, &plan.download_path).await?;
    run_code_command(
        &plan.code_binary,
        &plan.install_args,
        "installing VS Code extension",
    )?;
    if plan.launch_after_install {
        run_code_command(&plan.code_binary, &plan.launch_args, "launching VS Code")?;
    }
    Ok(())
}

async fn download_vsix(url: &Url, dest: &Path) -> Result<()> {
    let parent = dest
        .parent()
        .with_context(|| format!("download path has no parent: {}", dest.display()))?;
    fs::create_dir_all(parent)
        .with_context(|| format!("creating VSIX download directory {}", parent.display()))?;

    match url.scheme() {
        "file" => {
            let source = url
                .to_file_path()
                .map_err(|_| anyhow::anyhow!("invalid file URL for VSIX: {url}"))?;
            fs::copy(&source, dest).with_context(|| {
                format!(
                    "copying VSIX fixture from {} to {}",
                    source.display(),
                    dest.display()
                )
            })?;
        }
        "http" | "https" => {
            let response = reqwest::get(url.clone())
                .await
                .with_context(|| format!("downloading VSIX from {url}"))?
                .error_for_status()
                .with_context(|| format!("marketplace returned an error for {url}"))?;
            let bytes = response
                .bytes()
                .await
                .with_context(|| format!("reading VSIX response body from {url}"))?;
            fs::write(dest, bytes)
                .with_context(|| format!("writing downloaded VSIX to {}", dest.display()))?;
        }
        scheme => bail!("unsupported VSIX URL scheme `{scheme}`; expected file, http, or https"),
    }

    let metadata = fs::metadata(dest)
        .with_context(|| format!("checking downloaded VSIX at {}", dest.display()))?;
    if !metadata.is_file() || metadata.len() == 0 {
        bail!("downloaded VSIX is missing or empty: {}", dest.display());
    }
    Ok(())
}

fn run_code_command(binary: &str, args: &[String], context: &str) -> Result<()> {
    let status = Command::new(binary)
        .args(args)
        .status()
        .with_context(|| format!("{context} with `{binary}`"))?;
    if status.success() {
        Ok(())
    } else {
        bail!("`{binary}` failed while {context}: {status}");
    }
}

fn marketplace_vsix_url(
    marketplace: VscodeMarketplace,
    publisher: &str,
    extension_name: &str,
    version: &str,
) -> Result<Url> {
    validate_marketplace_identifier("publisher", publisher)?;
    validate_marketplace_identifier("extension name", extension_name)?;
    validate_extension_version(version)?;
    let url = match marketplace {
        VscodeMarketplace::VisualStudio => format!(
            "https://marketplace.visualstudio.com/_apis/public/gallery/publishers/{publisher}/vsextensions/{extension_name}/{version}/vspackage"
        ),
        VscodeMarketplace::OpenVsx => format!(
            "https://open-vsx.org/api/{publisher}/{extension_name}/{version}/file/{publisher}.{extension_name}-{version}.vsix"
        ),
    };
    Url::parse(&url).context("constructing marketplace VSIX URL")
}

fn validate_marketplace_identifier(field: &str, value: &str) -> Result<()> {
    if value.is_empty()
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
    {
        bail!("{field} contains unsupported marketplace URL characters: {value}");
    }
    Ok(())
}

fn validate_extension_version(version: &str) -> Result<()> {
    if version.is_empty()
        || !version
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'+'))
        || !version.contains('.')
    {
        bail!("invalid VS Code extension version `{version}`");
    }
    Ok(())
}

fn validate_vsix_url(url: &Url) -> Result<()> {
    match url.scheme() {
        "file" | "http" | "https" => Ok(()),
        scheme => bail!("unsupported VSIX URL scheme `{scheme}`; expected file, http, or https"),
    }
}

fn validate_emacs_archive_url(url: &Url) -> Result<()> {
    match url.scheme() {
        "file" | "http" | "https" => Ok(()),
        scheme => bail!(
            "unsupported Emacs package archive URL scheme `{scheme}`; expected file, http, or https"
        ),
    }
}

fn prompt_for_emacs_method() -> Result<EmacsInstallMethod> {
    if !atty::is(atty::Stream::Stdin) {
        bail!(
            "ah editor install emacs requires --method in non-interactive mode; supported methods are melpa, doom, spacemacs, and direct-clone"
        );
    }

    write_stdout_line("Select Emacs install method:")?;
    write_stdout_line("1) melpa")?;
    write_stdout_line("2) doom")?;
    write_stdout_line("3) spacemacs")?;
    write_stdout_line("4) direct-clone")?;
    let mut input = String::new();
    std::io::stdin().read_line(&mut input).context("reading Emacs install method")?;
    match input.trim() {
        "1" | "melpa" => Ok(EmacsInstallMethod::Melpa),
        "2" | "doom" => Ok(EmacsInstallMethod::Doom),
        "3" | "spacemacs" => Ok(EmacsInstallMethod::Spacemacs),
        "4" | "direct-clone" | "direct_clone" => Ok(EmacsInstallMethod::DirectClone),
        other => bail!("unsupported Emacs install method selection `{other}`"),
    }
}

fn confirm_install(force: bool, prompt: &str) -> Result<()> {
    if force {
        return Ok(());
    }
    if !atty::is(atty::Stream::Stdin) {
        bail!("confirmation required; rerun with --force in non-interactive mode");
    }

    write_stdout_line(&format!("{prompt} [y/N]"))?;
    let mut input = String::new();
    std::io::stdin().read_line(&mut input).context("reading install confirmation")?;
    match input.trim().to_ascii_lowercase().as_str() {
        "y" | "yes" => Ok(()),
        _ => bail!("installation cancelled"),
    }
}

/// The home the editor-plugin installer writes into.
///
/// This is a **write** root — `~/.emacs.d`, `~/.config/nvim`, `~/.doom.d` and
/// friends are created and overwritten here — so it must go through the
/// redirectable resolver. `dirs::home_dir()` is not: on Windows it is
/// `SHGetKnownFolderPath(FOLDERID_Profile)` and ignores `HOME`/`USERPROFILE`
/// entirely, so an installer test that isolated itself with those variables was
/// isolated on Linux and silently editing the developer's real editor
/// configuration on Windows.
fn home_dir() -> Result<PathBuf> {
    ah_core::resolve_effective_user_home()
        .context("could not resolve home directory for the editor plugin install")
}

fn default_emacs_source_dir() -> PathBuf {
    workspace_root_from_cli_crate().join("ide-plugins").join("emacs")
}

fn default_vim_source_dir() -> PathBuf {
    workspace_root_from_cli_crate().join("ide-plugins").join("nvim")
}

fn default_vim_config_path_for_manager(manager: VimPluginManager) -> PathBuf {
    let home = home_dir().unwrap_or_else(|_| PathBuf::from("."));
    match manager {
        VimPluginManager::VimPlug => home.join(".vimrc"),
        VimPluginManager::Lazy | VimPluginManager::Packer | VimPluginManager::NativePack => {
            std::env::var_os("XDG_CONFIG_HOME")
                .map(PathBuf::from)
                .unwrap_or_else(|| home.join(".config"))
                .join("nvim")
                .join("init.lua")
        }
    }
}

fn default_vim_pack_install_dir() -> PathBuf {
    let home = home_dir().unwrap_or_else(|_| PathBuf::from("."));
    std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".local").join("share"))
        .join("nvim")
        .join("site")
        .join("pack")
        .join("agent-harbor")
        .join("start")
        .join(VIM_PLUGIN_NAME)
}

fn discover_vim_config_path() -> Option<PathBuf> {
    default_vim_config_candidates().into_iter().find(|path| path.is_file())
}

fn default_vim_config_candidates() -> Vec<PathBuf> {
    let home = home_dir().unwrap_or_else(|_| PathBuf::from("."));
    let xdg_config = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".config"));
    vec![
        xdg_config.join("nvim").join("init.lua"),
        xdg_config.join("nvim").join("init.vim"),
        home.join(".vimrc"),
    ]
}

fn default_doom_module_source_dir() -> PathBuf {
    default_emacs_source_dir()
        .join("doom")
        .join("modules")
        .join("tools")
        .join(EMACS_PACKAGE_NAME)
}

fn default_spacemacs_layer_source_dir() -> PathBuf {
    default_emacs_source_dir()
        .join("spacemacs")
        .join("layers")
        .join(EMACS_PACKAGE_NAME)
}

fn workspace_root_from_cli_crate() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."))
}

fn melpa_init_snippet(plan: &EmacsInstallPlan) -> String {
    format!(
        r#"(require 'package)
(add-to-list 'package-archives '("{}" . "{}") t)
(package-initialize)
(unless (package-installed-p '{})
  (package-refresh-contents)
  (package-install '{}))
(require '{} nil t)"#,
        plan.melpa_channel.archive_name(),
        emacs_package_archive_location(&plan.melpa_url)
            .unwrap_or_else(|_| plan.melpa_url.to_string()),
        EMACS_PACKAGE_NAME,
        EMACS_PACKAGE_NAME,
        EMACS_PACKAGE_NAME
    )
}

fn emacs_package_archive_location(url: &Url) -> Result<String> {
    if url.scheme() == "file" {
        let path = url
            .to_file_path()
            .map_err(|_| anyhow::anyhow!("invalid file URL for Emacs package archive: {url}"))?;
        let mut path = path.to_string_lossy().into_owned();
        if !path.ends_with(std::path::MAIN_SEPARATOR) {
            path.push(std::path::MAIN_SEPARATOR);
        }
        Ok(path)
    } else {
        Ok(url.to_string())
    }
}

fn default_emacs_melpa_url(channel: EmacsMelpaChannel) -> Url {
    let url = match channel {
        EmacsMelpaChannel::Melpa => "https://melpa.org/packages/",
        EmacsMelpaChannel::MelpaStable => "https://stable.melpa.org/packages/",
    };
    Url::parse(url).expect("built-in MELPA URL is valid")
}

fn direct_clone_init_snippet(install_dir: &Path) -> String {
    format!(
        r#"(add-to-list 'load-path "{}")
(require '{} nil t)"#,
        escape_elisp_string(&install_dir.to_string_lossy()),
        EMACS_PACKAGE_NAME
    )
}

fn doom_init_snippet(module_dir: &Path) -> String {
    format!(
        ";; Agent Harbor Doom module installed at {}.\n;; Enable it by adding `agent-harbor` under `:tools` in your `(doom! ...)` block, then run `doom sync`.",
        module_dir.display()
    )
}

fn spacemacs_init_snippet(layer_dir: &Path) -> String {
    format!(
        r#";; Agent Harbor Spacemacs layer installed at {}.
;; Add `agent-harbor` to `dotspacemacs-configuration-layers`.
;; If this layer is outside ~/.emacs.d/private, add its parent to `dotspacemacs-configuration-layer-path`."#,
        layer_dir.display()
    )
}

fn append_managed_config_block(path: &Path, body: &str) -> Result<()> {
    append_managed_block(path, EMACS_INSTALL_BEGIN, EMACS_INSTALL_END, body, "Emacs")
}

fn append_vim_managed_config_block(path: &Path, body: &str) -> Result<()> {
    let prefix = if vim_config_uses_lua(path) {
        "--"
    } else {
        "\""
    };
    let begin = format!("{prefix} {VIM_INSTALL_BEGIN}");
    let end = format!("{prefix} {VIM_INSTALL_END}");
    append_managed_block(path, &begin, &end, body, "Vim")
}

fn append_managed_block(
    path: &Path,
    begin: &str,
    end_marker: &str,
    body: &str,
    label: &str,
) -> Result<()> {
    validate_writable_config_target(path)?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("creating {label} config directory {}", parent.display()))?;
    }

    let block = format!("{begin}\n{body}\n{end_marker}\n");
    let existing = match fs::File::open(path) {
        Ok(mut file) => {
            let mut contents = String::new();
            file.read_to_string(&mut contents)
                .with_context(|| format!("reading {}", path.display()))?;
            contents
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(err) => return Err(err).with_context(|| format!("opening {}", path.display())),
    };
    let next = replace_or_append_managed_block(&existing, begin, end_marker, &block);
    fs::write(path, next).with_context(|| format!("writing {label} config {}", path.display()))
}

fn replace_or_append_managed_block(
    existing: &str,
    begin: &str,
    end_marker: &str,
    block: &str,
) -> String {
    let Some(start) = existing.find(begin) else {
        let mut next = existing.to_string();
        if !next.is_empty() && !next.ends_with('\n') {
            next.push('\n');
        }
        if !next.is_empty() {
            next.push('\n');
        }
        next.push_str(block);
        return next;
    };
    let Some(relative_end) = existing[start..].find(end_marker) else {
        let mut next = existing.to_string();
        if !next.ends_with('\n') {
            next.push('\n');
        }
        next.push_str(block);
        return next;
    };
    let end = start + relative_end + end_marker.len();
    let mut next = String::with_capacity(existing.len() + block.len());
    next.push_str(&existing[..start]);
    next.push_str(block.trim_end());
    next.push_str(&existing[end..]);
    if !next.ends_with('\n') {
        next.push('\n');
    }
    next
}

fn validate_writable_config_target(path: &Path) -> Result<()> {
    if let Ok(link_target) = fs::read_link(path) {
        let target = if link_target.is_absolute() {
            link_target
        } else {
            path.parent().unwrap_or_else(|| Path::new(".")).join(link_target)
        };
        if path_points_into_nix_store(&target) {
            bail!(
                "{} is a symlink into /nix/store; edit the source config in your dotfiles and rebuild instead",
                path.display()
            );
        }
    }

    match fs::metadata(path) {
        Ok(metadata) => {
            if !metadata.is_file() {
                bail!("config target is not a file: {}", path.display());
            }
            if metadata.permissions().readonly() {
                bail!(
                    "config target is read-only: {}; edit the source config instead",
                    path.display()
                );
            }
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            if let Some(parent) = path.parent() {
                if path_points_into_nix_store(parent) {
                    bail!(
                        "{} is under /nix/store; edit the source config in your dotfiles instead",
                        path.display()
                    );
                }
            }
        }
        Err(err) => return Err(err).with_context(|| format!("checking {}", path.display())),
    }
    Ok(())
}

fn detect_vim_plugin_manager(path: &Path) -> Result<Option<VimPluginManager>> {
    let contents = match fs::read_to_string(path) {
        Ok(contents) => contents,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err).with_context(|| format!("reading {}", path.display())),
    };
    Ok(detect_vim_plugin_manager_from_contents(&contents))
}

fn detect_vim_plugin_manager_from_contents(contents: &str) -> Option<VimPluginManager> {
    if contents.contains("lazy.nvim")
        || contents.contains("require(\"lazy\")")
        || contents.contains("require('lazy')")
        || contents.contains("require(\"lazy\").setup")
        || contents.contains("require('lazy').setup")
    {
        return Some(VimPluginManager::Lazy);
    }
    if contents.contains("packer.nvim")
        || contents.contains("require(\"packer\")")
        || contents.contains("require('packer')")
        || contents.contains("packer.startup")
    {
        return Some(VimPluginManager::Packer);
    }
    if contents.contains("plug#begin") || contents.contains("Plug ") || contents.contains("Plug'") {
        return Some(VimPluginManager::VimPlug);
    }
    None
}

fn vim_manager_init_snippet(path: &Path, manager: VimPluginManager, plugin_dir: &Path) -> String {
    if manager == VimPluginManager::VimPlug {
        return vimscript_manager_init_snippet(manager, plugin_dir);
    }
    let lua = lua_manager_init_snippet(manager, plugin_dir);
    if vim_config_uses_lua(path) {
        lua
    } else {
        format!("lua << EOF\n{lua}\nEOF")
    }
}

fn lua_manager_init_snippet(manager: VimPluginManager, plugin_dir: &Path) -> String {
    let plugin_dir = escape_lua_string(&plugin_dir.to_string_lossy());
    let manager_note = match manager {
        VimPluginManager::Lazy => format!(
            r#"-- lazy.nvim spec:
-- {{ dir = "{plugin_dir}", name = "{VIM_PLUGIN_NAME}", config = function() require("agent-harbor").setup({{}}) end }}"#
        ),
        VimPluginManager::Packer => format!(
            r#"-- packer.nvim spec:
-- use {{ "{plugin_dir}", as = "{VIM_PLUGIN_NAME}", config = function() require("agent-harbor").setup({{}}) end }}"#
        ),
        VimPluginManager::VimPlug | VimPluginManager::NativePack => String::new(),
    };
    format!(
        r#"{manager_note}
local agent_harbor_plugin = "{plugin_dir}"
vim.opt.runtimepath:prepend(agent_harbor_plugin)
require("agent-harbor").setup({{}})"#
    )
}

fn vimscript_manager_init_snippet(manager: VimPluginManager, plugin_dir: &Path) -> String {
    let escaped_path = escape_vimscript_string(&plugin_dir.to_string_lossy());
    let manager_note = match manager {
        VimPluginManager::VimPlug => {
            format!("\" vim-plug snippet:\n\" Plug '{}'", escaped_path)
        }
        _ => String::new(),
    };
    format!(
        r#"{manager_note}
execute 'set runtimepath^=' . fnameescape('{escaped_path}')
if has('nvim')
  lua require('agent-harbor').setup({{}})
else
  silent! call agent_harbor#setup({{}})
endif"#
    )
}

fn vim_config_uses_lua(path: &Path) -> bool {
    path.extension().and_then(|ext| ext.to_str()) == Some("lua")
}

fn escape_lua_string(value: &str) -> String {
    value.replace('\\', "\\\\").replace('"', "\\\"")
}

fn escape_vimscript_string(value: &str) -> String {
    value.replace('\'', "''")
}

fn path_points_into_nix_store(path: &Path) -> bool {
    path.starts_with("/nix/store")
        || path
            .canonicalize()
            .map(|canonical| canonical.starts_with("/nix/store"))
            .unwrap_or(false)
}

fn copy_emacs_lisp_files(source_dir: &Path, install_dir: &Path, force: bool) -> Result<()> {
    if !source_dir.is_dir() {
        bail!(
            "Emacs source directory does not exist: {}",
            source_dir.display()
        );
    }
    if path_points_into_nix_store(install_dir) {
        bail!(
            "refusing to install into read-only Nix store path: {}",
            install_dir.display()
        );
    }
    fs::create_dir_all(install_dir)
        .with_context(|| format!("creating Emacs install directory {}", install_dir.display()))?;
    for entry in fs::read_dir(source_dir)
        .with_context(|| format!("reading Emacs source directory {}", source_dir.display()))?
    {
        let entry = entry?;
        let path = entry.path();
        if path.extension().and_then(|ext| ext.to_str()) != Some("el") {
            continue;
        }
        let dest = install_dir.join(entry.file_name());
        if dest.exists() && !force {
            continue;
        }
        fs::copy(&path, &dest)
            .with_context(|| format!("copying {} to {}", path.display(), dest.display()))?;
    }
    Ok(())
}

fn copy_tree(source_dir: &Path, dest_dir: &Path, overwrite: bool) -> Result<()> {
    if !source_dir.is_dir() {
        bail!("source directory does not exist: {}", source_dir.display());
    }
    if path_points_into_nix_store(dest_dir) {
        bail!(
            "refusing to install into read-only Nix store path: {}",
            dest_dir.display()
        );
    }
    fs::create_dir_all(dest_dir)
        .with_context(|| format!("creating destination directory {}", dest_dir.display()))?;
    for entry in fs::read_dir(source_dir)
        .with_context(|| format!("reading source directory {}", source_dir.display()))?
    {
        let entry = entry?;
        let source = entry.path();
        let dest = dest_dir.join(entry.file_name());
        if source.is_dir() {
            copy_tree(&source, &dest, overwrite)?;
        } else if overwrite || !dest.exists() {
            fs::copy(&source, &dest)
                .with_context(|| format!("copying {} to {}", source.display(), dest.display()))?;
        }
    }
    Ok(())
}

fn escape_elisp_string(value: &str) -> String {
    value.replace('\\', "\\\\").replace('"', "\\\"")
}

impl EmacsMelpaChannel {
    fn archive_name(self) -> &'static str {
        match self {
            EmacsMelpaChannel::Melpa => "melpa",
            EmacsMelpaChannel::MelpaStable => "melpa-stable",
        }
    }
}

impl VimPluginManager {
    fn display_name(self) -> &'static str {
        match self {
            VimPluginManager::Lazy => "lazy.nvim",
            VimPluginManager::Packer => "packer.nvim",
            VimPluginManager::VimPlug => "vim-plug",
            VimPluginManager::NativePack => "native packages",
        }
    }
}

pub fn build_launch_plan(args: &EditorLaunchArgs) -> Result<EditorLaunchPlan> {
    let (editor, binary) = resolve_editor(&args.editor)?;
    let cwd = args
        .cwd
        .clone()
        .unwrap_or(std::env::current_dir().context("resolving current working directory")?);
    if !cwd.is_dir() {
        bail!("editor launch cwd is not a directory: {}", cwd.display());
    }

    let mut env = BTreeMap::new();
    if args.sandboxed {
        env.insert("AH_SANDBOXED".to_string(), "1".to_string());
    }
    if let Some(url) = &args.daemon_url {
        env.insert("AH_DAEMON_URL".to_string(), url.clone());
    }
    if let Some(pid_file) = &args.daemon_pid_file {
        env.insert(
            "AH_DAEMON_PID_FILE".to_string(),
            pid_file.to_string_lossy().into_owned(),
        );
    }
    if let Some(pid_file) = &args.webui_pid_file {
        env.insert(
            "AH_WEBUI_PID_FILE".to_string(),
            pid_file.to_string_lossy().into_owned(),
        );
    }

    Ok(EditorLaunchPlan {
        requested_editor: args.editor.clone(),
        editor,
        binary,
        cwd,
        args: args.args.clone(),
        sandboxed: args.sandboxed,
        env,
    })
}

fn resolve_editor(editor: &str) -> Result<(SupportedEditor, String)> {
    match editor {
        "emacs" => Ok((SupportedEditor::Emacs, "emacs".to_string())),
        "neovim" | "nvim" | "vim" => Ok((SupportedEditor::Neovim, "nvim".to_string())),
        other => bail!(
            "unsupported editor `{other}`; supported editors are emacs, neovim, nvim, and vim"
        ),
    }
}

fn dry_run_evidence(plan: &EditorLaunchPlan) -> EditorLaunchDryRun<'_> {
    EditorLaunchDryRun {
        requested_editor: &plan.requested_editor,
        editor: plan.editor,
        binary: &plan.binary,
        cwd: plan.cwd.to_string_lossy().into_owned(),
        args: &plan.args,
        sandboxed: plan.sandboxed,
        env: &plan.env,
        preflight: EditorLaunchPreflight {
            platform: std::env::consts::OS,
            os_sandbox_requested: plan.sandboxed,
            os_sandbox_established: false,
            status: if plan.sandboxed {
                "env-only"
            } else {
                "not-requested"
            },
            message: if plan.sandboxed {
                "AH_SANDBOXED=1 marks the editor launch environment only; supported editor integrations use BranchFS or sandbox-diff rather than OS-level retarget"
            } else {
                "sandboxed mode was not requested"
            },
        },
    }
}

#[cfg(test)]
mod home_isolation_tests {
    /// Regression: the editor-plugin installer must write inside the home this
    /// process was told to use.
    ///
    /// `home_dir()` here is a real write root — the Emacs/Doom/Spacemacs and
    /// Neovim install methods create and overwrite files under it — and it
    /// resolved through `dirs::home_dir()`. On Windows that is
    /// `SHGetKnownFolderPath(FOLDERID_Profile)`, a registry read that ignores
    /// `HOME` and `USERPROFILE` entirely, so an installer test that isolated
    /// itself with those variables was isolated on Linux and editing the
    /// developer's real editor configuration on Windows.
    ///
    /// The `assert_ne!` proves the fixture is meaningful on BOTH platform
    /// families: with `_AH_TEST_HOME` pointing at the isolated directory and
    /// `HOME`/`USERPROFILE` at a different decoy, the old resolver returns the
    /// decoy on unix and the real profile on Windows — never the isolated home.
    #[test]
    #[serial_test::serial(env)]
    fn editor_install_home_stays_inside_an_isolated_home() {
        let _env = crate::test_env::EnvSnapshot::take();
        let isolated = tempfile::TempDir::new().expect("create isolated home");
        let decoy = tempfile::TempDir::new().expect("create decoy home");

        std::env::set_var("HOME", decoy.path());
        std::env::set_var("USERPROFILE", decoy.path());
        std::env::set_var(ah_core::AH_TEST_HOME_ENV, isolated.path());

        let unredirected = dirs::home_dir();
        assert_ne!(
            unredirected.as_deref(),
            Some(isolated.path()),
            "fixture is meaningless: dirs::home_dir() already returns the \
             isolated home ({unredirected:?}), so this would pass on the old code"
        );

        let resolved = super::home_dir().expect("an isolated home must resolve");
        assert_eq!(
            resolved,
            isolated.path(),
            "the editor installer resolved {} — the developer's own editor \
             configuration lives under {:?}",
            resolved.display(),
            unredirected
        );

        std::env::remove_var(ah_core::AH_TEST_HOME_ENV);
    }
}
