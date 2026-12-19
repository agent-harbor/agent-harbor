// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah cloud attach` / `ah cloud detach`: start or stop live event capture of
//! an existing remote cloud session on an Agent Harbor server
//! (`specs/Cloud-Session-Event-Capture.md` CACP-AREQ2, CACP-D2, CACP-D3).
//!
//! The server runs the capture (`POST /api/v1/cloud/sessions/attach`) and
//! answers the Agent Harbor session whose ordinary event stream
//! (`/api/v1/sessions/{id}/events`) carries it, so every Agent Harbor surface
//! shows the remote session; attaching again joins the running capture.
//! `detach` stops the server's observer and never touches the remote
//! session.

use clap::Args;
use serde_json::{Value, json};

use super::commands::{CloudCommandFailed, Ctx};

type CmdResult<T> = Result<T, CloudCommandFailed>;

/// `ah cloud attach` / `ah cloud detach`.
#[derive(Args, Clone, Debug)]
pub struct AttachArgs {
    /// The remote session's id, or its web URL (the last path segment is the
    /// id: `https://cursor.com/agents/bc-…`, `https://claude.ai/code/session_…`)
    #[arg(value_name = "ID_OR_URL")]
    pub target: String,
    /// The Agent Harbor server that runs the capture (a `[servers.<name>]`
    /// entry or a URL; default: the configured cloud registry server)
    #[arg(long, value_name = "NAME|URL")]
    pub server: Option<String>,
}

/// The request body both routes take.
fn body(ctx: &Ctx, args: &AttachArgs) -> Value {
    let service = ctx.service.unwrap_or(ah_cloud_sessions::ServiceId::Claude);
    json!({"service": service, "externalIdOrUrl": args.target})
}

async fn post(ctx: &Ctx, args: &AttachArgs, path: &str) -> CmdResult<Value> {
    // The id is checked here too, so a malformed one is a usage error that
    // never reaches a server.
    ah_cloud_sessions::capture::target::resolve_external_id(&args.target)
        .map_err(|e| CloudCommandFailed::new("usage", e.to_string(), ctx.json))?;
    let server = match &args.server {
        Some(server) => server.clone(),
        None => super::registry::configured_registry_server(&ctx.access.user_config_path)
            .map_err(|e| CloudCommandFailed::new("registry", format!("{e:#}"), ctx.json))?
            .ok_or_else(|| {
                CloudCommandFailed::new(
                    "usage",
                    "no server runs the capture: pass --server <NAME|URL>, or configure the \
                     cloud registry server",
                    ctx.json,
                )
            })?,
    };
    let client = crate::server_access::resolve_server_access(&server, &ctx.access)
        .and_then(|access| access.rest_client(ah_rest_client::AuthConfig::default()))
        .map_err(|e| CloudCommandFailed::new("registry", format!("{e:#}"), ctx.json))?;
    let body = body(ctx, args);
    client
        .request_json_with_headers::<Value, Value>(
            reqwest::Method::POST,
            path,
            reqwest::header::HeaderMap::new(),
            Some(&body),
        )
        .await
        .map_err(|e| {
            let code = match &e {
                ah_rest_client::RestClientError::ServerError { status, .. }
                    if status.as_u16() == 400 =>
                {
                    "usage"
                }
                ah_rest_client::RestClientError::ServerError { status, .. }
                    if status.as_u16() == 501 =>
                {
                    super::commands::UNSUPPORTED
                }
                _ => "registry",
            };
            CloudCommandFailed::new(code, e.to_string(), ctx.json)
        })
}

/// `ah cloud attach <ID_OR_URL>`.
pub(super) async fn attach(ctx: &Ctx, args: &AttachArgs) -> CmdResult<()> {
    let answer = post(ctx, args, "/api/v1/cloud/sessions/attach").await?;
    if ctx.json {
        return ctx.print_json(&answer);
    }
    let session = answer["sessionId"].as_str().unwrap_or_default();
    let joined = answer["joinedExisting"].as_bool().unwrap_or(false);
    ctx.print_line(format!(
        "{} {} → session {session}{}",
        answer["service"].as_str().unwrap_or_default(),
        answer["externalSessionId"].as_str().unwrap_or_default(),
        if joined {
            " (joined the running capture)"
        } else {
            ""
        }
    ))?;
    ctx.print_line(format!(
        "live events: {}",
        answer["eventsUrl"].as_str().unwrap_or_default()
    ))
}

/// `ah cloud detach <ID_OR_URL>`.
pub(super) async fn detach(ctx: &Ctx, args: &AttachArgs) -> CmdResult<()> {
    let answer = post(ctx, args, "/api/v1/cloud/sessions/detach").await?;
    if ctx.json {
        return ctx.print_json(&answer);
    }
    ctx.print_line(if answer["detached"].as_bool() == Some(true) {
        "detached; the remote session keeps running"
    } else {
        "no capture of that session was attached"
    })
}
