// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! REST-backed human feedback commands.

use std::path::PathBuf;

use ah_rest_api_contract::RespondToFeedbackRequest;
use anyhow::{Context, Result, bail};
use clap::{Args, Subcommand};
use serde_json::json;

use crate::config::Config;
use crate::rest_cli::{
    RestTargetArgs, encode_path_segment_path, print_json, print_json_value, write_stdout,
    write_stdout_line,
};

#[derive(Debug, Clone, Args)]
pub struct FeedbackArgs {
    #[command(subcommand)]
    pub command: FeedbackCommands,
}

#[derive(Debug, Clone, Subcommand)]
pub enum FeedbackCommands {
    /// List feedback requests for a task.
    List(FeedbackListArgs),
    /// Show one feedback request.
    Show(FeedbackShowArgs),
    /// Respond to a feedback request.
    Respond(FeedbackRespondArgs),
    /// Withdraw a feedback request.
    Withdraw(FeedbackWithdrawArgs),
    /// Manage feedback content files.
    Content(FeedbackContentArgs),
}

#[derive(Debug, Clone, Args)]
pub struct FeedbackListArgs {
    #[command(flatten)]
    pub rest: RestTargetArgs,
    #[arg(long = "task")]
    pub task_id: String,
    #[arg(long)]
    pub status: Option<String>,
    #[arg(long = "type")]
    pub feedback_type: Option<String>,
    #[arg(long = "session")]
    pub session_id: Option<String>,
}

#[derive(Debug, Clone, Args)]
pub struct FeedbackShowArgs {
    #[command(flatten)]
    pub rest: RestTargetArgs,
    #[arg(long = "task")]
    pub task_id: String,
    pub feedback_id: String,
}

#[derive(Debug, Clone, Args)]
pub struct FeedbackRespondArgs {
    #[command(flatten)]
    pub rest: RestTargetArgs,
    #[arg(long = "task")]
    pub task_id: String,
    pub feedback_id: String,
    /// JSON object to store as the structured response.
    #[arg(long = "response-json", conflicts_with = "response_file")]
    pub response_json: Option<String>,
    /// File containing the structured response JSON object.
    #[arg(long = "response-file", conflicts_with = "response_json")]
    pub response_file: Option<PathBuf>,
    /// Convenience text response for question feedback.
    #[arg(long, conflicts_with_all = ["response_json", "response_file"])]
    pub text: Option<String>,
    #[arg(long)]
    pub comment: Option<String>,
}

#[derive(Debug, Clone, Args)]
pub struct FeedbackWithdrawArgs {
    #[command(flatten)]
    pub rest: RestTargetArgs,
    #[arg(long = "task")]
    pub task_id: String,
    pub feedback_id: String,
}

#[derive(Debug, Clone, Args)]
pub struct FeedbackContentArgs {
    #[command(subcommand)]
    pub command: FeedbackContentCommands,
}

#[derive(Debug, Clone, Subcommand)]
pub enum FeedbackContentCommands {
    /// List feedback content files.
    List(FeedbackContentListArgs),
    /// Fetch one feedback content file.
    Get(FeedbackContentGetArgs),
    /// Upload one feedback content file.
    Put(FeedbackContentPutArgs),
    /// Delete one feedback content file.
    Delete(FeedbackContentDeleteArgs),
}

#[derive(Debug, Clone, Args)]
pub struct FeedbackContentListArgs {
    #[command(flatten)]
    pub rest: RestTargetArgs,
    #[arg(long = "task")]
    pub task_id: String,
    pub feedback_id: String,
}

#[derive(Debug, Clone, Args)]
pub struct FeedbackContentGetArgs {
    #[command(flatten)]
    pub rest: RestTargetArgs,
    #[arg(long = "task")]
    pub task_id: String,
    pub feedback_id: String,
    pub path: String,
}

#[derive(Debug, Clone, Args)]
pub struct FeedbackContentPutArgs {
    #[command(flatten)]
    pub rest: RestTargetArgs,
    #[arg(long = "task")]
    pub task_id: String,
    pub feedback_id: String,
    pub path: String,
    #[arg(long = "file")]
    pub file: PathBuf,
    #[arg(long = "content-type")]
    pub content_type: Option<String>,
}

#[derive(Debug, Clone, Args)]
pub struct FeedbackContentDeleteArgs {
    #[command(flatten)]
    pub rest: RestTargetArgs,
    #[arg(long = "task")]
    pub task_id: String,
    pub feedback_id: String,
    pub path: String,
}

impl FeedbackArgs {
    pub async fn run(self, config: &Config, json: bool) -> Result<()> {
        match self.command {
            FeedbackCommands::List(args) => args.run(config, json).await,
            FeedbackCommands::Show(args) => args.run(config, json).await,
            FeedbackCommands::Respond(args) => args.run(config, json).await,
            FeedbackCommands::Withdraw(args) => args.run(config, json).await,
            FeedbackCommands::Content(args) => args.run(config, json).await,
        }
    }
}

impl FeedbackListArgs {
    async fn run(self, config: &Config, json_output: bool) -> Result<()> {
        let target = self.rest.client(config)?;
        let mut path = format!("/api/v1/tasks/{}/feedback", self.task_id);
        let mut params = Vec::new();
        if let Some(status) = self.status {
            params.push(("status", status));
        }
        if let Some(feedback_type) = self.feedback_type {
            params.push(("type", feedback_type));
        }
        if let Some(session_id) = self.session_id {
            params.push(("sessionId", session_id));
        }
        if !params.is_empty() {
            path.push('?');
            path.push_str(
                &params
                    .into_iter()
                    .map(|(key, value)| format!("{key}={value}"))
                    .collect::<Vec<_>>()
                    .join("&"),
            );
        }
        let response: serde_json::Value = target.get_json(&path).await?;
        if json_output {
            print_json_value(response)
        } else {
            let items = response["items"].as_array().cloned().unwrap_or_default();
            for item in items {
                write_stdout_line(format!(
                    "{}\t{}\t{}",
                    item["id"].as_str().unwrap_or_default(),
                    item["type"].as_str().unwrap_or_default(),
                    item["status"].as_str().unwrap_or_default()
                ))?;
            }
            Ok(())
        }
    }
}

impl FeedbackShowArgs {
    async fn run(self, config: &Config, json_output: bool) -> Result<()> {
        let target = self.rest.client(config)?;
        let response: serde_json::Value = target
            .get_json(&format!(
                "/api/v1/tasks/{}/feedback/{}",
                self.task_id, self.feedback_id
            ))
            .await?;
        if json_output {
            print_json_value(response)
        } else {
            write_stdout_line(format!(
                "{}\t{}",
                response["id"].as_str().unwrap_or_default(),
                response["question"].as_str().unwrap_or_default()
            ))
        }
    }
}

impl FeedbackRespondArgs {
    async fn run(self, config: &Config, json_output: bool) -> Result<()> {
        let target = self.rest.client(config)?;
        let response_payload = feedback_response_payload(
            self.response_json.as_deref(),
            self.response_file.as_ref(),
            self.text.as_deref(),
        )?;
        let request = RespondToFeedbackRequest {
            response: response_payload,
            comment: self.comment,
        };
        let response: serde_json::Value = target
            .post_json(
                &format!(
                    "/api/v1/tasks/{}/feedback/{}/respond",
                    self.task_id, self.feedback_id
                ),
                &request,
            )
            .await?;
        if json_output {
            print_json_value(response)
        } else {
            write_stdout_line(format!(
                "answered {}",
                response["id"].as_str().unwrap_or(&self.feedback_id)
            ))
        }
    }
}

impl FeedbackWithdrawArgs {
    async fn run(self, config: &Config, json_output: bool) -> Result<()> {
        let target = self.rest.client(config)?;
        let response: serde_json::Value = target
            .delete_json(&format!(
                "/api/v1/tasks/{}/feedback/{}",
                self.task_id, self.feedback_id
            ))
            .await?;
        if json_output {
            print_json_value(response)
        } else {
            write_stdout_line(format!(
                "withdrawn {}",
                response["id"].as_str().unwrap_or(&self.feedback_id)
            ))
        }
    }
}

impl FeedbackContentArgs {
    async fn run(self, config: &Config, json: bool) -> Result<()> {
        match self.command {
            FeedbackContentCommands::List(args) => args.run(config, json).await,
            FeedbackContentCommands::Get(args) => args.run(config, json).await,
            FeedbackContentCommands::Put(args) => args.run(config, json).await,
            FeedbackContentCommands::Delete(args) => args.run(config, json).await,
        }
    }
}

impl FeedbackContentListArgs {
    async fn run(self, config: &Config, json_output: bool) -> Result<()> {
        let target = self.rest.client(config)?;
        let response: serde_json::Value = target
            .get_json(&format!(
                "/api/v1/tasks/{}/feedback/{}/content",
                self.task_id, self.feedback_id
            ))
            .await?;
        if json_output {
            print_json_value(response)
        } else {
            for item in response["items"].as_array().cloned().unwrap_or_default() {
                write_stdout_line(format!(
                    "{}\t{}",
                    item["path"].as_str().unwrap_or_default(),
                    item["contentType"].as_str().unwrap_or_default()
                ))?;
            }
            Ok(())
        }
    }
}

impl FeedbackContentGetArgs {
    async fn run(self, config: &Config, json_output: bool) -> Result<()> {
        let target = self.rest.client(config)?;
        let raw = target
            .get_raw(&format!(
                "/api/v1/tasks/{}/feedback/{}/content/{}",
                self.task_id,
                self.feedback_id,
                encode_path_segment_path(&self.path)
            ))
            .await?;
        if json_output {
            print_json(&json!({
                "feedbackId": self.feedback_id,
                "taskId": self.task_id,
                "path": self.path,
                "status": raw.status.as_u16(),
                "contentType": raw.content_type,
                "sizeBytes": raw.bytes.len(),
                "text": String::from_utf8(raw.bytes).ok(),
            }))
        } else {
            write_stdout(String::from_utf8_lossy(&raw.bytes))
        }
    }
}

impl FeedbackContentPutArgs {
    async fn run(self, config: &Config, json_output: bool) -> Result<()> {
        let target = self.rest.client(config)?;
        let bytes = std::fs::read(&self.file)
            .with_context(|| format!("failed to read {}", self.file.display()))?;
        let response: serde_json::Value = target
            .put_bytes_json(
                &format!(
                    "/api/v1/tasks/{}/feedback/{}/content/{}",
                    self.task_id,
                    self.feedback_id,
                    encode_path_segment_path(&self.path)
                ),
                bytes,
                self.content_type.as_deref(),
            )
            .await?;
        if json_output {
            print_json_value(response)
        } else {
            write_stdout_line(response["file"]["path"].as_str().unwrap_or(&self.path))
        }
    }
}

impl FeedbackContentDeleteArgs {
    async fn run(self, config: &Config, json_output: bool) -> Result<()> {
        let target = self.rest.client(config)?;
        let response: serde_json::Value = target
            .delete_json(&format!(
                "/api/v1/tasks/{}/feedback/{}/content/{}",
                self.task_id,
                self.feedback_id,
                encode_path_segment_path(&self.path)
            ))
            .await?;
        if json_output {
            print_json_value(response)
        } else {
            write_stdout_line(format!("deleted {}", self.path))
        }
    }
}

fn feedback_response_payload(
    response_json: Option<&str>,
    response_file: Option<&PathBuf>,
    text: Option<&str>,
) -> Result<serde_json::Value> {
    if let Some(text) = text {
        return Ok(json!({ "text": text }));
    }
    if let Some(raw) = response_json {
        return serde_json::from_str(raw).context("--response-json must be valid JSON");
    }
    if let Some(path) = response_file {
        let raw = std::fs::read_to_string(path)
            .with_context(|| format!("failed to read {}", path.display()))?;
        return serde_json::from_str(&raw).context("--response-file must contain valid JSON");
    }
    bail!("feedback respond requires --text, --response-json, or --response-file")
}
