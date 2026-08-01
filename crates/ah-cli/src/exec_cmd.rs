// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use ah_domain_types::NodejsInterpreter;
use anyhow::{Context, Result};
use clap::Args;
use std::io::{BufRead, BufReader};
use std::process::{Command, Stdio};

use crate::rest_cli::RestTargetArgs;

/// Execute a workflow script using the Generalized Workflow Engine
#[derive(Args, Clone)]
pub struct ExecArgs {
    #[command(flatten)]
    pub rest: RestTargetArgs,

    /// The workflow script to execute (e.g., `ah-lib/workflows/implement.ts`)
    #[arg()]
    pub workflow: String,

    /// Arguments to pass to the workflow script
    #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
    pub args: Vec<String>,
}

impl ExecArgs {
    pub async fn run(
        &self,
        repo_root: &std::path::Path,
        config: &crate::config::Config,
    ) -> Result<()> {
        let mut script_path = repo_root
            .join("ah-lib")
            .join("dist")
            .join("workflows")
            .join(format!("{}.js", self.workflow));
            
        if !script_path.exists() {
            script_path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../ah-lib/dist/workflows")
                .join(format!("{}.js", self.workflow));
        }
        
        if !script_path.exists() {
            // fallback for full path
            script_path = std::path::PathBuf::from(&self.workflow);
        }

        // Use the NodejsInterpreter resolution from ah_core
        let node_cmd =
            ah_core::nodejs_interpreter::find_nodejs_interpreter(&NodejsInterpreter::Auto)
                .context("Failed to resolve NodeJS interpreter")?;

        let target = self.rest.client_or_start_local_daemon(config).await?;
        let base_url = target.base_url();
        let api_url = base_url.to_string();

        let mut sdk_url = base_url.clone();
        if !sdk_url.path().ends_with("/api/v1/") && !sdk_url.path().ends_with("/api/v1") {
            sdk_url = sdk_url.join("api/v1").unwrap();
        }
        let sdk_url_str = sdk_url.to_string();

        // Extract the API key or Bearer token from the resolved AuthConfig
        let auth_token = match &target.rest_client().auth().method {
            ah_rest_client::AuthMethod::ApiKey(token) => token.clone(),
            ah_rest_client::AuthMethod::Bearer(token) => token.clone(),
            ah_rest_client::AuthMethod::None => String::new(),
        };

        let mut child_cmd = Command::new(&node_cmd.path);
        child_cmd.envs(node_cmd.env_vars);
        child_cmd.env("AH_REST_BASE_URL", &api_url);
        child_cmd.env("AH_SDK_BASE_URL", &sdk_url_str);
        if !auth_token.is_empty() {
            child_cmd.env("AH_API_KEY", &auth_token);
        }

        let mut child = child_cmd
            .arg(&script_path)
            .args(&self.args)
            .stdout(Stdio::piped())
            .spawn()
            .context("Failed to spawn workflow script")?;

        let stdout = child.stdout.take().unwrap();
        let reader = BufReader::new(stdout);

        let mut in_dry_run_prompt = false;
        for line in reader.lines() {
            let line: String = line?;
            if line.starts_with("@dry-run-prompt") {
                in_dry_run_prompt = true;
                let custom_marker = line.trim_start_matches("@dry-run-prompt").trim();
                if custom_marker.is_empty() {
                    println!("---- BEGIN AGENTIC DRIVER PROMPT ----");
                } else {
                    println!("{}", custom_marker);
                }
            } else if line.starts_with("@end-dry-run-prompt") {
                in_dry_run_prompt = false;
                let custom_marker = line.trim_start_matches("@end-dry-run-prompt").trim();
                if custom_marker.is_empty() {
                    println!("---- END AGENTIC DRIVER PROMPT ----");
                } else {
                    println!("{}", custom_marker);
                }
            } else if in_dry_run_prompt {
                println!("{}", line);
            } else if line.starts_with("@run-script ") {
                let script_to_run = line.trim_start_matches("@run-script ");
                println!("--> Yielding control to rigid script: {}", script_to_run);

                let mut parts = script_to_run.split_whitespace();
                let script = parts.next().unwrap_or("");
                let args: Vec<&str> = parts.collect();

                let inner_node_cmd =
                    ah_core::nodejs_interpreter::find_nodejs_interpreter(&NodejsInterpreter::Auto)
                        .context("Failed to resolve NodeJS interpreter")?;

                let mut child_cmd = Command::new(&inner_node_cmd.path);
                child_cmd.envs(inner_node_cmd.env_vars);
                child_cmd.env("AH_REST_BASE_URL", &api_url);
                child_cmd.env("AH_SDK_BASE_URL", &sdk_url_str);
                if !auth_token.is_empty() {
                    child_cmd.env("AH_API_KEY", &auth_token);
                }

                let mut inner_child = child_cmd
                    .arg(script)
                    .args(args)
                    .stdout(Stdio::piped())
                    .stderr(Stdio::inherit())
                    .spawn()
                    .context("Failed to spawn rigid loop script")?;

                if let Some(inner_stdout) = inner_child.stdout.take() {
                    let inner_reader = BufReader::new(inner_stdout);
                    for inner_line in inner_reader.lines() {
                        let inner_line = inner_line?;
                        if inner_line.starts_with("@dry-run-prompt") {
                            in_dry_run_prompt = true;
                            let custom_marker =
                                inner_line.trim_start_matches("@dry-run-prompt").trim();
                            if custom_marker.is_empty() {
                                println!("---- BEGIN AGENTIC DRIVER PROMPT ----");
                            } else {
                                println!("{}", custom_marker);
                            }
                        } else if inner_line.starts_with("@end-dry-run-prompt") {
                            in_dry_run_prompt = false;
                            let custom_marker =
                                inner_line.trim_start_matches("@end-dry-run-prompt").trim();
                            if custom_marker.is_empty() {
                                println!("---- END AGENTIC DRIVER PROMPT ----");
                            } else {
                                println!("{}", custom_marker);
                            }
                        } else if in_dry_run_prompt {
                            println!("{}", inner_line);
                        } else {
                            println!("{}", inner_line);
                        }
                    }
                }
                inner_child.wait()?;
            } else if line.starts_with("@spawn-script ") {
                let script_to_spawn = line.trim_start_matches("@spawn-script ");
                println!("--> Spawning concurrent script: {}", script_to_spawn);

                let mut parts = script_to_spawn.split_whitespace();
                let script = parts.next().unwrap_or("");
                let args: Vec<&str> = parts.collect();

                let inner_node_cmd =
                    ah_core::nodejs_interpreter::find_nodejs_interpreter(&NodejsInterpreter::Auto)
                        .context("Failed to resolve NodeJS interpreter")?;

                let mut child_cmd = Command::new(&inner_node_cmd.path);
                child_cmd.envs(inner_node_cmd.env_vars);
                child_cmd.env("AH_REST_BASE_URL", &api_url);
                child_cmd.env("AH_SDK_BASE_URL", &sdk_url_str);
                if !auth_token.is_empty() {
                    child_cmd.env("AH_API_KEY", &auth_token);
                }

                child_cmd
                    .arg(script)
                    .args(args)
                    .spawn()
                    .context("Failed to spawn background script")?;
            } else {
                println!("{}", line);
            }
        }

        let status = child.wait()?;

        if !status.success() {
            anyhow::bail!("Workflow script failed with status {}", status);
        }

        Ok(())
    }
}
