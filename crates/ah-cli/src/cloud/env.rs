// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah cloud env …`: cloud environments declared once in
//! `.agents/cloud-environments.toml` and rendered into each service's own
//! configuration (`specs/Cloud-Environments.md` § Commands, CENV-AREQ1).
//!
//! The commands are thin: `ah-cloud-sessions` owns the declaration, the
//! access fragment and the renderers. `render` writes nothing remote.

use std::path::{Path, PathBuf};

use ah_cloud_sessions::{
    AccessError, Declaration, DeclarationError, RenderedEnvironment, ServiceId, render,
    resolve_access,
};
use clap::{Args, Subcommand};
use serde_json::json;

use super::commands::CloudCommandFailed;
use crate::rest_cli::write_stdout_line;

/// `ah cloud env` subcommands.
#[derive(Subcommand, Clone, Debug)]
pub enum EnvCommands {
    /// Render one declared environment into one service's artifacts (setup
    /// text, committed files, service settings); writes nothing remote
    ///
    /// Without `--out` the artifacts are printed; with it they are written
    /// under the directory, beside `render.json` (the manifest, with the
    /// rendered digest). A declaration that holds a secret value is refused
    /// naming the key (exit 2).
    Render(RenderArgs),
}

/// Where the declaration is read from.
#[derive(Args, Clone, Debug, Default)]
pub struct DeclarationArgs {
    /// The declaration file (default: `.agents/cloud-environments.toml` in
    /// the current directory or its nearest parent that has one)
    #[arg(long, value_name = "PATH")]
    pub file: Option<PathBuf>,
}

/// `ah cloud env render`.
#[derive(Args, Clone, Debug)]
pub struct RenderArgs {
    /// The environment (`[environment.<name>]`)
    pub environment: String,
    /// The service: claude, codex, cursor, copilot or antigravity
    #[arg(long, default_value = "claude")]
    pub service: ServiceId,
    /// Write the artifacts and `render.json` under this directory instead
    /// of printing them
    #[arg(long, value_name = "DIR")]
    pub out: Option<PathBuf>,
    #[command(flatten)]
    pub declaration: DeclarationArgs,
}

/// The stable error code of a refused declaration (exit 2, a usage error).
pub const INVALID_DECLARATION: &str = "invalid_declaration";

fn fail_declaration(error: &DeclarationError, json: bool) -> CloudCommandFailed {
    let code = match error {
        DeclarationError::Read { .. } | DeclarationError::NotFound { .. } => "not_found",
        _ => INVALID_DECLARATION,
    };
    CloudCommandFailed::new(code, error.to_string(), json)
}

fn fail_access(error: &AccessError, json: bool) -> CloudCommandFailed {
    let code = match error {
        AccessError::Command { .. } => "access_failed",
        AccessError::UnknownImplementation { .. } | AccessError::Invalid { .. } => {
            INVALID_DECLARATION
        }
    };
    CloudCommandFailed::new(code, error.to_string(), json)
}

/// The declaration `args` names, with the workspace root its commands run
/// in (the directory holding `.agents/`).
fn load_declaration(
    args: &DeclarationArgs,
    json: bool,
) -> Result<(PathBuf, Declaration), CloudCommandFailed> {
    let (path, declaration) = match &args.file {
        Some(file) => (file.clone(), Declaration::load(file)),
        None => {
            let cwd = std::env::current_dir().map_err(|e| {
                CloudCommandFailed::new(
                    "usage",
                    format!("cannot read the current directory: {e}"),
                    json,
                )
            })?;
            match Declaration::discover(&cwd) {
                Ok((path, declaration)) => (path, Ok(declaration)),
                Err(e) => return Err(fail_declaration(&e, json)),
            }
        }
    };
    let declaration = declaration.map_err(|e| fail_declaration(&e, json))?;
    Ok((workspace_root(&path), declaration))
}

/// `<root>/.agents/cloud-environments.toml` → `<root>`; any other file's
/// own directory.
fn workspace_root(declaration: &Path) -> PathBuf {
    let dir = declaration.parent().unwrap_or(Path::new("."));
    if dir.file_name().is_some_and(|n| n == ".agents") {
        dir.parent().unwrap_or(Path::new(".")).to_path_buf()
    } else {
        dir.to_path_buf()
    }
}

/// Render `environment` for `service` from the loaded declaration.
pub fn render_environment(
    declaration: &Declaration,
    root: &Path,
    environment: &str,
    service: ServiceId,
    json: bool,
) -> Result<RenderedEnvironment, CloudCommandFailed> {
    let env = declaration.environment(environment).map_err(|e| fail_declaration(&e, json))?;
    let family = declaration.family_of(env);
    let access = resolve_access(env, family, service, root).map_err(|e| fail_access(&e, json))?;
    render(service, env, &access).map_err(|e| fail_declaration(&e, json))
}

fn print(text: impl AsRef<str>, json: bool) -> Result<(), CloudCommandFailed> {
    write_stdout_line(text).map_err(|e| CloudCommandFailed::new("output", format!("{e:#}"), json))
}

/// Run `ah cloud env <subcommand>`.
pub async fn run(command: EnvCommands, json: bool) -> Result<(), CloudCommandFailed> {
    match command {
        EnvCommands::Render(args) => {
            let (root, declaration) = load_declaration(&args.declaration, json)?;
            let rendered =
                render_environment(&declaration, &root, &args.environment, args.service, json)?;
            if let Some(out) = &args.out {
                rendered.write_to_dir(out).map_err(|e| {
                    CloudCommandFailed::new(
                        "output",
                        format!("cannot write the rendering under {}: {e}", out.display()),
                        json,
                    )
                })?;
            }
            if json {
                let mut manifest = rendered.manifest_json();
                if args.out.is_none() {
                    manifest["contents"] = json!(
                        rendered
                            .artifacts
                            .iter()
                            .map(|(path, a)| (path.clone(), a.content.clone()))
                            .collect::<std::collections::BTreeMap<_, _>>()
                    );
                }
                let text = serde_json::to_string_pretty(&manifest)
                    .map_err(|e| CloudCommandFailed::new("output", e.to_string(), json))?;
                return print(text, json);
            }
            match &args.out {
                Some(out) => {
                    print(
                        format!(
                            "rendered {} for {} into {} ({})",
                            rendered.environment,
                            rendered.service,
                            out.display(),
                            rendered.digest()
                        ),
                        json,
                    )?;
                    for (path, artifact) in &rendered.artifacts {
                        print(
                            format!("  {path}  ({})", describe(&artifact.destination)),
                            json,
                        )?;
                    }
                    Ok(())
                }
                None => {
                    print(
                        format!(
                            "# {} for {} ({})",
                            rendered.environment,
                            rendered.service,
                            rendered.digest()
                        ),
                        json,
                    )?;
                    for (path, artifact) in &rendered.artifacts {
                        print(
                            format!("\n==> {path} ({}) <==", describe(&artifact.destination)),
                            json,
                        )?;
                        print(artifact.content.trim_end(), json)?;
                    }
                    Ok(())
                }
            }
        }
    }
}

fn describe(destination: &ah_cloud_sessions::Destination) -> String {
    match destination {
        ah_cloud_sessions::Destination::Commit => "commit".to_string(),
        ah_cloud_sessions::Destination::Setting(name) => format!("service setting: {name}"),
    }
}
