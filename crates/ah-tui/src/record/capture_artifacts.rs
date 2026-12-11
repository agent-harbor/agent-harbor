// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The recorder's fallback: the `LlmRequest` events a session's capture
//! artifacts (`captures.ndjson` and `plaintext/`) rebuild when none of its
//! live events reached the recording (`specs/LLM-Request-Capture.md`
//! LRC-AREQ8).

use super::*;

/// The `LlmRequest` events the capture artifacts in `out_dir` rebuild, and
/// the requests they cannot: a request whose `plaintext/` body is gone, as
/// the capture wrapper removes a recorded exchange's and evicts the oldest
/// past the session's cap (`specs/LLM-Request-Capture.md` LRC-AREQ8), is
/// reported by its `seq` (with whether `body-evictions.ndjson` names it)
/// rather than failing the rest.
pub(super) fn llm_request_events_from_capture_artifacts(
    out_dir: &Path,
) -> Result<Vec<SessionEvent>> {
    let captures_path = out_dir.join("captures.ndjson");
    let captures = fs::read_to_string(&captures_path)
        .with_context(|| format!("read request-capture log {}", captures_path.display()))?;
    let plaintext_dir = out_dir.join("plaintext");
    let mut events = Vec::new();
    let mut encoder = capture_artifact_encoder(out_dir);
    let mut missing = Vec::new();

    for (idx, line) in captures.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let capture: RequestCaptureRecord = serde_json::from_str(line)
            .with_context(|| format!("parse request-capture record {}", idx + 1))?;
        let seq = format!("{:04}", idx + 1);
        let bodies =
            fs::read(plaintext_dir.join(format!("{seq}.request.body"))).and_then(|request| {
                Ok((
                    request,
                    fs::read(plaintext_dir.join(format!("{seq}.response.body")))?,
                ))
            });
        let (request_body, response_body) = match bodies {
            Ok(bodies) => bodies,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                missing.push((idx + 1) as u64);
                continue;
            }
            Err(error) => {
                return Err(error).with_context(|| format!("read the bodies of capture {seq}"));
            }
        };
        if let Some(event) =
            session_event_from_capture(&capture, &request_body, &response_body, &mut encoder)
        {
            events.push(event);
        }
    }

    if !missing.is_empty() {
        let evicted = evicted_capture_seqs(out_dir);
        let (evicted, absent): (Vec<u64>, Vec<u64>) =
            missing.into_iter().partition(|seq| evicted.contains(seq));
        warn!(
            out_dir = %out_dir.display(),
            ?evicted,
            ?absent,
            rebuilt = events.len(),
            "request-capture artifacts lack the bodies of some requests; they cannot be rebuilt \
             (evicted past the session's cap, or removed)"
        );
    }

    Ok(events)
}

/// The `seq`s `body-evictions.ndjson` in `out_dir` names (LRC-AREQ8).
fn evicted_capture_seqs(out_dir: &Path) -> std::collections::BTreeSet<u64> {
    fs::read_to_string(out_dir.join("body-evictions.ndjson"))
        .unwrap_or_default()
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .filter(|entry| entry.get("outcome").and_then(|v| v.as_str()) == Some("body_evicted"))
        .filter_map(|entry| entry.get("seq").and_then(|v| v.as_u64()))
        .collect()
}

pub(super) fn available_llm_request_events_from_capture_artifacts(
    out_dir: &Path,
) -> Result<Vec<SessionEvent>> {
    let captures_path = out_dir.join("captures.ndjson");
    let captures = fs::read_to_string(&captures_path)
        .with_context(|| format!("read request-capture log {}", captures_path.display()))?;
    let plaintext_dir = out_dir.join("plaintext");
    let mut events = Vec::new();
    let mut encoder = capture_artifact_encoder(out_dir);

    for (idx, line) in captures.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let capture: RequestCaptureRecord = serde_json::from_str(line)
            .with_context(|| format!("parse request-capture record {}", idx + 1))?;
        let seq = format!("{:04}", idx + 1);
        let Ok(request_body) = fs::read(plaintext_dir.join(format!("{seq}.request.body"))) else {
            continue;
        };
        let Ok(response_body) = fs::read(plaintext_dir.join(format!("{seq}.response.body"))) else {
            continue;
        };
        if let Some(event) =
            session_event_from_capture(&capture, &request_body, &response_body, &mut encoder)
        {
            events.push(event);
        }
    }

    Ok(events)
}
