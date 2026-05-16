// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Editor launch helpers for Agent Harbor editor integrations.
//!
//! `ah editor launch` intentionally proves only command construction and
//! process environment setup.  Model-B OS retarget proof remains exclusively
//! tied to the daemon `sandbox-retarget` response returning `retargeted=true`.

use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail};
use clap::{Args, Subcommand, ValueEnum};
use serde::{Deserialize, Serialize};
use url::Url;

const VSCODE_EXTENSION_MANIFEST: &str = include_str!("../../../ide-plugins/vscode/package.json");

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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ValueEnum)]
#[serde(rename_all = "kebab-case")]
#[value(rename_all = "kebab-case")]
pub enum VscodeMarketplace {
    VisualStudio,
    OpenVsx,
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
                "AH_SANDBOXED=1 will make editor integrations call daemon sandbox-retarget; this launcher does not claim OS isolation without a daemon retargeted=true response"
            } else {
                "sandboxed mode was not requested"
            },
        },
    }
}
