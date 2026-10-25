// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah desktop webdriver-run` — run an app under the Linux AT-SPI WebDriver.
//!
//! KDE's `selenium-webdriver-at-spi-run` owns the WebDriver service lifecycle:
//! it starts the service, launches the target process, and tears the service
//! down when that process exits. This command exposes that contract directly so
//! other `ah desktop` commands can inspect or drive the target app through the
//! default Appium/WebDriver endpoint while this command remains running.

#![allow(clippy::disallowed_methods)] // CLI command intentionally inherits stdio

use anyhow::{Context, Result};
use clap::Args;
use std::path::PathBuf;

const LINUX_ATSPI_RUNNER: &str = "selenium-webdriver-at-spi-run";

#[derive(Args, Clone, Debug)]
pub struct WebdriverRunArgs {
    /// WebDriver port to expose. Other `ah desktop` commands should point
    /// `--endpoint` at `http://127.0.0.1:<port>`.
    #[arg(long, default_value_t = 4723)]
    pub port: u16,

    /// Directory where the AT-SPI runner writes screenshots, recordings, and
    /// diagnostic logs.
    #[arg(long, default_value = "/tmp/ah-desktop-artifacts")]
    pub artifact_dir: PathBuf,

    /// Target application command to run under the WebDriver service.
    pub command: String,

    /// Arguments passed to the target application.
    #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
    pub args: Vec<String>,
}

impl WebdriverRunArgs {
    pub async fn run(self) -> Result<()> {
        #[cfg(not(target_os = "linux"))]
        {
            let _ = &self;
            anyhow::bail!("desktop webdriver-run is only implemented for Linux");
        }

        #[cfg(target_os = "linux")]
        {
            self.run_linux().await
        }
    }

    #[cfg(target_os = "linux")]
    async fn run_linux(&self) -> Result<()> {
        let runner = which::which(LINUX_ATSPI_RUNNER).with_context(|| {
            format!("{LINUX_ATSPI_RUNNER} is required for Linux desktop tree automation")
        })?;
        std::fs::create_dir_all(&self.artifact_dir).with_context(|| {
            format!(
                "create desktop WebDriver artifact dir {}",
                self.artifact_dir.display()
            )
        })?;

        let spec = webdriver_runner_spec(self);
        let mut cmd = tokio::process::Command::new(runner);
        for (key, value) in &spec.env {
            cmd.env(key, value);
        }
        cmd.arg(&spec.command);
        cmd.args(&spec.args);
        cmd.stdin(std::process::Stdio::inherit());
        cmd.stdout(std::process::Stdio::inherit());
        cmd.stderr(std::process::Stdio::inherit());

        eprintln!(
            "Starting Linux AT-SPI WebDriver at http://127.0.0.1:{} for {}",
            self.port, self.command
        );
        let status = cmd.status().await.context("run Linux AT-SPI WebDriver wrapper")?;
        if !status.success() {
            anyhow::bail!("Linux AT-SPI WebDriver wrapper exited with {status}");
        }
        Ok(())
    }
}

#[derive(Debug, PartialEq, Eq)]
struct WebdriverRunnerSpec {
    env: Vec<(String, String)>,
    command: String,
    args: Vec<String>,
}

fn webdriver_runner_spec(args: &WebdriverRunArgs) -> WebdriverRunnerSpec {
    WebdriverRunnerSpec {
        env: vec![
            ("FLASK_PORT".to_string(), args.port.to_string()),
            (
                "APPIUM_ARTIFACT_OUTPUT_PATH".to_string(),
                args.artifact_dir.display().to_string(),
            ),
        ],
        command: args.command.clone(),
        args: args.args.clone(),
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use clap::Parser;

    #[derive(Parser)]
    struct TestCli {
        #[command(flatten)]
        args: WebdriverRunArgs,
    }

    #[test]
    #[serial_test::parallel(env)]
    fn webdriver_runner_spec_sets_port_artifact_dir_and_target_command() {
        let args = WebdriverRunArgs {
            port: 4729,
            artifact_dir: PathBuf::from("/tmp/ah-cu-test"),
            command: "chromium".to_string(),
            args: vec!["--app=http://127.0.0.1:3001".to_string()],
        };

        let spec = webdriver_runner_spec(&args);

        assert_eq!(
            spec.env,
            vec![
                ("FLASK_PORT".to_string(), "4729".to_string()),
                (
                    "APPIUM_ARTIFACT_OUTPUT_PATH".to_string(),
                    "/tmp/ah-cu-test".to_string()
                ),
            ]
        );
        assert_eq!(spec.command, "chromium");
        assert_eq!(spec.args, vec!["--app=http://127.0.0.1:3001"]);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn webdriver_run_args_accept_browser_style_hyphenated_target_flags() {
        let cli = TestCli::try_parse_from([
            "test",
            "--port",
            "4730",
            "chromium",
            "--user-data-dir=/tmp/profile",
            "--app=http://127.0.0.1:3001",
        ])
        .expect("target browser flags should be passed through");

        assert_eq!(cli.args.port, 4730);
        assert_eq!(cli.args.command, "chromium");
        assert_eq!(
            cli.args.args,
            vec![
                "--user-data-dir=/tmp/profile".to_string(),
                "--app=http://127.0.0.1:3001".to_string()
            ]
        );
    }
}
