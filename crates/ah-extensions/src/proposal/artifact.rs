// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The Markdown proposal artifact `<artifact_dir>/prop_<ULID>.md`: its
//! deterministic rendering, and the workspace-confined, atomic writes that
//! create it and append the decision and the execution receipt to it.
//!
//! # Path safety
//!
//! `artifact_dir` comes from a connector manifest and the workspace belongs to
//! the agent the proposal is about, so every filesystem step runs through a
//! held directory handle ([`cap_std::fs::Dir`]) opened on the canonical
//! workspace root: a path (or a symlink an agent plants in the outbox) that
//! leads outside the workspace is refused by the handle itself, not by a check
//! that a swap could race. Appends open the artifact once, without following a
//! symlink and without blocking on a FIFO, and refuse anything but a
//! single-link regular file whose first line names this proposal
//! ([`append_section`]).
//!
//! The confinement is to the workspace root the proposal names. On
//! `POST /api/v1/proposals` that is the workspace the server recorded for the
//! requesting session, never a path the caller sends
//! (`specs/Department-SaaS-Connectors.md` §"Approval Proposals", "Which
//! workspace"); the handle keeps a manifest's `artifact_dir` or a planted
//! symlink from leading outside it.
//!
//! # Atomicity
//!
//! The artifact is written to a temporary name and published with a hard link,
//! which fails if the name exists, so a reader sees either no artifact or a
//! complete one, and a name is never overwritten. Appends are single `write`
//! calls of a complete section followed by `fsync`.
//!
//! # Content
//!
//! The artifact holds what the spec lists: the exact API payload (the call's
//! arguments), a summary, the requesting session id and the cited supporting
//! documents, plus the approval route and, later, the decision and receipt. It
//! holds no credential (the gateway never sees one) and nothing the agent did
//! not itself put in the arguments. Every value is rendered as a code span or
//! inside a fence longer than any backtick run it contains, so an argument
//! cannot inject Markdown structure into the page a human approves from.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use cap_fs_ext::{FollowSymlinks, OpenOptionsFollowExt};
use cap_std::ambient_authority;
use cap_std::fs::{Dir, OpenOptions};

use super::{
    ExecutionReceipt, ProposalDecision, ProposalError, ProposalRecord, ProposalStatus,
    RoutingOutcome, is_safe_relative_path,
};

/// How much of a receiver's answer the artifact quotes; the proposal store keeps all
/// of it.
const MAX_RESPONSE_CHARS: usize = 16 * 1024;

/// The first line of every proposal artifact, naming its proposal. Appends
/// check it.
pub fn marker_line(id: &str) -> String {
    format!("<!-- ah-proposal v1 id={id} -->")
}

fn artifact_error(err: impl std::fmt::Display) -> ProposalError {
    ProposalError::Artifact(err.to_string())
}

/// Validate `artifact_dir`, create it under the canonical workspace root (a
/// symlink that would lead outside is refused), and return the canonical root
/// with the artifact's workspace-relative path `<artifact_dir>/<id>.md`.
pub fn reserve_path(
    workspace_root: &Path,
    artifact_dir: &str,
    id: &str,
) -> Result<(PathBuf, String), ProposalError> {
    if !is_safe_relative_path(artifact_dir) {
        return Err(ProposalError::UnsafePath(format!(
            "artifact_dir '{artifact_dir}' is not a workspace-relative path"
        )));
    }
    let root = workspace_root.canonicalize().map_err(|err| {
        ProposalError::UnsafePath(format!(
            "workspace root {} is not readable: {err}",
            workspace_root.display()
        ))
    })?;
    let handle = Dir::open_ambient_dir(&root, ambient_authority()).map_err(artifact_error)?;
    handle.create_dir_all(artifact_dir).map_err(|err| {
        ProposalError::UnsafePath(format!(
            "artifact_dir '{artifact_dir}' cannot be created inside the workspace: {err}"
        ))
    })?;
    Ok((
        root,
        format!("{}/{id}.md", artifact_dir.trim_end_matches('/')),
    ))
}

/// The directory handle and file name of a record's artifact.
fn open_parent(record: &ProposalRecord) -> Result<(Dir, String), ProposalError> {
    let relative = Path::new(&record.artifact_path);
    let name = relative
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| ProposalError::UnsafePath(record.artifact_path.clone()))?
        .to_string();
    let parent = relative.parent().unwrap_or_else(|| Path::new("."));
    let root = Dir::open_ambient_dir(&record.workspace_root, ambient_authority())
        .map_err(artifact_error)?;
    let dir = if parent.as_os_str().is_empty() {
        root
    } else {
        root.open_dir(parent).map_err(artifact_error)?
    };
    Ok((dir, name))
}

/// Create the artifact: render it, write it to a temporary file, and publish
/// it atomically without overwriting.
pub fn write_new(record: &ProposalRecord) -> Result<(), ProposalError> {
    let (dir, name) = open_parent(record)?;
    let temporary = format!(".{name}.tmp");
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    let mut file = dir.open_with(&temporary, &options).map_err(artifact_error)?;
    let written = file.write_all(render(record).as_bytes()).and_then(|()| file.sync_all());
    drop(file);
    if let Err(err) = written {
        let _ = dir.remove_file(&temporary);
        return Err(artifact_error(err));
    }
    let published = dir.hard_link(&temporary, &dir, &name);
    let _ = dir.remove_file(&temporary);
    published.map_err(|err| {
        if err.kind() == std::io::ErrorKind::AlreadyExists {
            ProposalError::Artifact(format!("{} already exists", record.artifact_path))
        } else {
            artifact_error(err)
        }
    })
}

/// Best-effort removal of a just-created artifact (a recording failure undoing
/// the write).
pub fn remove(record: &ProposalRecord) {
    if let Ok((dir, name)) = open_parent(record) {
        let _ = dir.remove_file(&name);
    }
}

/// Append a rendered section to the artifact: only to the regular file this
/// proposal wrote (its first line is the marker), never through a symlink.
///
/// The artifact lives in a workspace the requesting agent can write, so the
/// agent may have replaced it by the time a decision is appended. Everything
/// therefore happens on **one** handle, opened once:
///
/// - `O_NOFOLLOW` (`FollowSymlinks::No`): a symlink at the name is refused, not
///   followed to a file elsewhere;
/// - `O_NONBLOCK`: a FIFO at the name cannot block the open (it is refused by
///   the type check that follows); on a regular file the flag has no effect;
/// - the handle's own metadata must be a regular file with one link, so a hard
///   link to a file outside the outbox (which would carry the marker the agent
///   copied into it) is refused too;
/// - the marker is read and the section appended through that same handle, so
///   swapping the name between the check and the write changes nothing.
pub fn append_section(record: &ProposalRecord, section: &str) -> Result<(), ProposalError> {
    let foreign = || {
        ProposalError::Artifact(format!(
            "{} is not this proposal's artifact",
            record.artifact_path
        ))
    };
    let (dir, name) = open_parent(record)?;
    let mut options = OpenOptions::new();
    options.read(true).append(true).follow(FollowSymlinks::No);
    #[cfg(unix)]
    {
        use cap_std::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NONBLOCK);
    }
    let mut file = dir.open_with(&name, &options).map_err(artifact_error)?;
    let metadata = file.metadata().map_err(artifact_error)?;
    if !metadata.is_file() {
        return Err(foreign());
    }
    #[cfg(unix)]
    {
        use cap_std::fs::MetadataExt;
        if metadata.nlink() != 1 {
            return Err(foreign());
        }
    }
    let marker = marker_line(&record.id);
    let mut first = vec![0u8; marker.len()];
    file.read_exact(&mut first).map_err(|_| foreign())?;
    if first != marker.as_bytes() {
        return Err(foreign());
    }
    // `O_APPEND`: every write goes to the end, whatever was read.
    file.write_all(section.as_bytes()).map_err(artifact_error)?;
    file.sync_all().map_err(artifact_error)
}

// ---------------------------------------------------------------------------
// Rendering
// ---------------------------------------------------------------------------

/// A Markdown code span holding `text` (control characters replaced by spaces).
fn code_span(text: &str) -> String {
    let clean: String = text.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
    let longest = longest_run(&clean, '`');
    let ticks = "`".repeat(longest + 1);
    let pad = if clean.starts_with('`') || clean.ends_with('`') {
        " "
    } else {
        ""
    };
    format!("{ticks}{pad}{clean}{pad}{ticks}")
}

fn longest_run(text: &str, needle: char) -> usize {
    let (mut best, mut current) = (0, 0);
    for c in text.chars() {
        if c == needle {
            current += 1;
            best = best.max(current);
        } else {
            current = 0;
        }
    }
    best
}

/// A fenced block of `language` holding `body`, fenced longer than any
/// backtick run inside it.
fn fenced(language: &str, body: &str) -> String {
    let fence = "`".repeat(longest_run(body, '`').max(2) + 1);
    format!("{fence}{language}\n{body}\n{fence}\n")
}

/// The approver's note as a block quote, one `> ` per line.
fn quoted(note: &str) -> String {
    note.lines().map(|line| format!("> {line}\n")).collect()
}

fn truncate_chars(text: &str, limit: usize) -> String {
    if text.chars().count() <= limit {
        return text.to_string();
    }
    let mut cut: String = text.chars().take(limit).collect();
    cut.push_str("\n… (truncated; the full answer is in the proposal record)");
    cut
}

/// Render the artifact for a record: deterministic for a given record.
pub fn render(record: &ProposalRecord) -> String {
    let mut out = String::new();
    out.push_str(&marker_line(&record.id));
    out.push('\n');
    out.push_str(&format!("# Approval proposal {}\n\n", record.id));
    out.push_str("| Field | Value |\n| --- | --- |\n");
    let mut row = |field: &str, value: String| {
        out.push_str(&format!("| {field} | {value} |\n"));
    };
    row("Proposal", code_span(&record.id));
    row("Status when written", code_span("pending"));
    row(
        "Connector",
        format!(
            "{} (department {})",
            code_span(&record.extension),
            code_span(&record.department)
        ),
    );
    row("Tool", code_span(&record.tool));
    row("Approval category", code_span(&record.approval_category));
    if let Some(amount) = record.amount_usd {
        let field = record.amount_field.as_deref().unwrap_or("");
        row(
            "Amount (USD)",
            format!("{amount:.2} (from {})", code_span(field)),
        );
    }
    row(
        "Requesting session",
        record.session_id.as_deref().map_or_else(|| "none".to_string(), code_span),
    );
    row("Created", code_span(&record.created_at));
    row("Idempotency key", code_span(&record.id));
    out.push_str("\n## Summary\n\n");
    out.push_str(&record.summary);
    out.push_str("\n\n## Payload\n\nThe exact tool-call arguments that are sent to the connector if this proposal is approved:\n\n");
    let pretty =
        serde_json::to_string_pretty(&record.arguments).unwrap_or_else(|_| "{}".to_string());
    out.push_str(&fenced("json", &pretty));
    out.push_str("\n## Approval routing\n\n");
    out.push_str(&format!(
        "- Category: {}\n",
        code_span(&record.routing.category)
    ));
    if record.routing.chain.is_empty() {
        out.push_str("- Escalation chain: none configured\n");
    } else {
        let chain: Vec<String> = record.routing.chain.iter().map(|role| code_span(role)).collect();
        out.push_str(&format!("- Escalation chain: {}\n", chain.join(" > ")));
    }
    match (record.routing.outcome, record.routing.notify_level) {
        (RoutingOutcome::Unrestricted, _) => {
            out.push_str("- Routed to: the local user (no organization context)\n");
        }
        (RoutingOutcome::Routed, Some(index)) => {
            let level = &record.routing.levels[index];
            if level.covering.is_empty() {
                out.push_str(&format!(
                    "- Routed to: {} (asked by role; nobody is bound to it yet)\n",
                    code_span(&level.role)
                ));
            } else {
                let people: Vec<String> = level.covering.iter().map(|p| code_span(p)).collect();
                out.push_str(&format!(
                    "- Routed to: {} ({})\n",
                    code_span(&level.role),
                    people.join(", ")
                ));
            }
            if index > 0 && record.amount_usd.is_some() {
                out.push_str(
                    "- Escalated past earlier levels whose spend envelope does not cover the amount\n",
                );
            }
        }
        (RoutingOutcome::EnvelopeExhausted, _) => {
            out.push_str(
                "- **No approver in the chain has a spend envelope that covers the amount.** It \
                 cannot be approved until the organization's spend envelopes change; it can be \
                 rejected.\n",
            );
        }
        _ => out.push_str(
            "- **No approver is configured for this category.** It cannot be approved until the \
             organization's context names one; it can be rejected.\n",
        ),
    }
    out.push_str("\n## Supporting documents\n\n");
    if record.supporting_documents.is_empty() {
        out.push_str("None cited.\n");
    } else {
        for document in &record.supporting_documents {
            out.push_str(&format!("- {}\n", code_span(document)));
        }
    }
    out
}

/// The `## Decision` section appended when a proposal is approved or rejected.
pub fn render_decision(record: &ProposalRecord, decision: &ProposalDecision) -> String {
    let verdict = match record.status {
        ProposalStatus::Approved => "approved",
        ProposalStatus::Rejected => "rejected",
        ProposalStatus::Pending => "pending",
    };
    let mut out = String::from("\n## Decision\n\n");
    out.push_str(&format!("- Decision: **{verdict}**\n"));
    let by = match &decision.person {
        Some(person) => format!(
            "{} (account {})",
            code_span(person),
            code_span(&decision.subject)
        ),
        None => code_span(&decision.subject),
    };
    out.push_str(&format!("- Decided by: {by}\n"));
    if let Some(credential) = &decision.credential {
        out.push_str(&format!("- Credential: {}\n", code_span(credential)));
    }
    out.push_str(&format!("- Decided at: {}\n", code_span(&decision.at)));
    if let Some(note) = &decision.note {
        out.push_str("- Note:\n\n");
        out.push_str(&quoted(note));
    }
    out
}

/// The `## Execution receipt` section appended when the effect ended.
pub fn render_receipt(receipt: &ExecutionReceipt) -> String {
    let mut out = String::from("\n## Execution receipt\n\n");
    out.push_str(&format!("- Outcome: {}\n", code_span(&receipt.outcome)));
    out.push_str(&format!(
        "- Idempotency key: {}\n",
        code_span(&receipt.idempotency_key)
    ));
    if let Some(status) = receipt.status {
        out.push_str(&format!("- Receiver status: {status}\n"));
    }
    out.push_str(&format!("- Attempts: {}\n", receipt.attempts));
    out.push_str(&format!("- Recorded at: {}\n", code_span(&receipt.at)));
    let body = match &receipt.response {
        serde_json::Value::String(text) => text.clone(),
        other => serde_json::to_string_pretty(other).unwrap_or_default(),
    };
    out.push_str("\nReceiver answer:\n\n");
    out.push_str(&fenced("json", &truncate_chars(&body, MAX_RESPONSE_CHARS)));
    out
}

/// The `## Escalation` section appended when an over-envelope approval was
/// refused and escalated.
pub fn render_escalation(record: &ProposalRecord, index: usize) -> String {
    let escalation = &record.escalations[index];
    let to = escalation.to_role.as_deref().map_or_else(
        || "nobody (no chain level covers the amount)".to_string(),
        code_span,
    );
    let from = escalation
        .from_person
        .as_deref()
        .map_or_else(|| code_span(&escalation.from_subject), code_span);
    format!(
        "\n## Escalation\n\n- {} tried to approve above their spend envelope at {}\n- Escalated to: {to}\n",
        from,
        code_span(&escalation.at),
    )
}
