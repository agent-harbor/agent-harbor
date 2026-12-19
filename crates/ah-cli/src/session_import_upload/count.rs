// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah session import --count`: this host's sessions that the import would
//! upload, against what the server holds for each
//! (`specs/Fleet-Session-Archive.md` §3, "Which of a host's sessions the
//! server holds"; Hub-Synced-Session-Search HSS1).
//!
//! A count:
//!
//! 1. enumerates the host's sessions as the import does, with no discovery of
//!    its own: a dry run of every session ([`super::run_upload`] with
//!    `--all --dry-run`), which converts only what its per-file state cannot
//!    vouch for and writes nothing;
//! 2. asks the server, through `POST /api/v1/sessions/import/held`, which of
//!    the sessions the dry run reports `unchanged`, `would-upload` or
//!    `growing` (a session whose finalize the import deferred) it
//!    holds under this host's origin node, in batches of at most
//!    [`ah_rest_api_contract::SESSION_IMPORT_HELD_MAX_KEYS`] keys, waiting
//!    out the server's `429` answers ([`super::pacing`]);
//! 3. sorts each into one of five categories ([`Category`]): held as it is
//!    now, held but older, growing with its finalize deferred, registered
//!    with its upload unfinished, or missing;
//! 4. reports, besides, the import's own local markers: sessions whose
//!    upload failed in an earlier run (the next run retries them) and sessions
//!    the converter refused.
//!
//! "As it is now" compares the server's `converter_version`, `native_len` and
//! `native_sha256` with the session's current values. For a session the dry
//! run reports `unchanged`, or `growing` with no detail (nothing for a real
//! run to do), those are the values the import state recorded
//! the server acknowledging, which the dry run just matched against the
//! file. For a session it would upload and the server holds, they are
//! computed by converting it once more (the dry run's report carries no
//! hashes); a session the server does not hold needs no conversion.
//!
//! "Growing" is a held session whose recording is not finalized because the
//! import deferred its finalize (§3 "Finalize of a grown session"). The
//! server cannot tell it from an upload a killed run left, so the import
//! state decides: it records the deferral with the server's high-water mark
//! once every frame of the growth was acknowledged, and the session counts
//! as growing when the server's `acknowledged_seq`, `converter_version`,
//! `native_len` and `native_sha256` are the ones the state recorded. Any
//! other recording that is not finalized is an unfinished upload. A
//! deferred session whose file grew again since counts as growing too: the
//! server holds every frame the import sent, and the next run appends the
//! rest.
//!
//! The count writes nothing: not to the server (the route is read-only), not
//! to the import state (it is opened read-only), not to the native stores.
//! A server that cannot be reached, or refuses the lookup, fails the count
//! before anything is reported, so no partial count reads as a complete one.

use std::collections::BTreeMap;
use std::path::PathBuf;

use ah_config_types::import::ImportConfig;
use ah_rest_api_contract::{
    SESSION_IMPORT_HELD_MAX_KEYS, SessionImportHeld, SessionImportHeldRequest, SessionImportKey,
};
use anyhow::{Context as _, Result, anyhow, bail};
use clap::ValueEnum;
use serde::Serialize;

use super::pacing::paced;
use super::state::{FileState, ImportState, StateKey};
use super::{SessionAction, SessionResult, UploadArgs, credentials, run_upload};
use crate::rest_cli::{print_json, write_stdout};
use crate::session_file_cmd::SessionFileAgent;
use crate::session_import::{CONVERTER_VERSION, convert_planned_session, local_host_name};

/// The schema name of the JSON report.
pub const COUNT_SCHEMA: &str = "ah.session-import-count.v1";

/// How many missing sessions the report lists by default.
pub const DEFAULT_MISSING_SAMPLE: usize = 20;

/// The output format of `--count`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, ValueEnum)]
pub enum CountFormat {
    /// A table for a person.
    #[default]
    Text,
    /// One JSON object, schema [`COUNT_SCHEMA`].
    Json,
}

/// What `ah session import --count` was asked to do.
#[derive(Debug, Clone)]
pub struct CountArgs {
    /// `--server`: overrides `[import] server`.
    pub server: Option<String>,
    /// Only these formats (default: every format).
    pub agents: Vec<SessionFileAgent>,
    /// Keys per request, 1 to `SESSION_IMPORT_HELD_MAX_KEYS`.
    pub batch_size: usize,
    /// How many missing sessions the report lists.
    pub missing_sample: usize,
}

impl Default for CountArgs {
    fn default() -> Self {
        Self {
            server: None,
            agents: Vec::new(),
            batch_size: SESSION_IMPORT_HELD_MAX_KEYS,
            missing_sample: DEFAULT_MISSING_SAMPLE,
        }
    }
}

/// Where one session stands on the server.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Category {
    /// Held with its recording finalized, from the session as it is now.
    HeldCurrent,
    /// Held with its recording finalized, from an older state of the session
    /// (its length, hash or converter differ): the next run uploads it again.
    HeldOlder,
    /// Held with every frame the import uploaded acknowledged, but not
    /// finalized: the session grew and its finalize waits for its file to be
    /// quiet (growing, finalize deferred). Not counted as held.
    Growing,
    /// Registered, but its recording is not finalized for another reason: an
    /// upload that did not finish.
    UploadUnfinished,
    /// Not held.
    Missing,
}

/// Sessions per category; `local` is their sum.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct Counts {
    /// The sessions the import would upload (it holds them or would send
    /// them).
    pub local: u64,
    pub held_current: u64,
    pub held_older: u64,
    /// Growing, finalize deferred ([`Category::Growing`]).
    pub growing: u64,
    pub upload_unfinished: u64,
    pub missing: u64,
}

impl Counts {
    fn add(&mut self, category: Category) {
        self.local += 1;
        match category {
            Category::HeldCurrent => self.held_current += 1,
            Category::HeldOlder => self.held_older += 1,
            Category::Growing => self.growing += 1,
            Category::UploadUnfinished => self.upload_unfinished += 1,
            Category::Missing => self.missing += 1,
        }
    }
}

/// The import's own markers on this host.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct LocalMarkers {
    /// Sessions whose upload failed (refused by the server, or the server was
    /// unreachable) in an earlier run; the next run retries them.
    pub retry: u64,
    /// Sessions the converter refused or never finished converting; they are
    /// not counted in `local`.
    pub unconvertible: u64,
    /// Sessions the import leaves out (§3 "Exclusions"); not in `local`.
    pub excluded: u64,
}

/// One session the server does not hold.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MissingSession {
    pub agent: SessionFileAgent,
    pub native_session_id: String,
    pub path: PathBuf,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub store_session_id: Option<String>,
    /// An earlier run's upload of it failed.
    pub retry: bool,
}

/// The report of a count (`--format json`, schema [`COUNT_SCHEMA`]).
#[derive(Debug, Clone, Serialize)]
pub struct CountReport {
    pub schema: &'static str,
    /// The server asked.
    pub server: String,
    /// This host's name, as the import names it to the server.
    pub host: String,
    /// The origin node the server looked the keys up under.
    pub origin_node: String,
    /// Over every agent.
    pub totals: Counts,
    /// Per agent (the import's format names).
    pub agents: BTreeMap<String, Counts>,
    pub markers: LocalMarkers,
    /// The first missing sessions, ordered by path, at most
    /// `missing_sample_limit`.
    pub missing_sample: Vec<MissingSession>,
    pub missing_sample_limit: usize,
    /// How many lookup requests the count sent.
    pub requests: u64,
}

/// Run `ah session import --count` and print its report.
///
/// # Errors
///
/// When the server or its credential cannot be resolved, the dry run fails,
/// or the server cannot be reached or refuses a lookup; nothing is printed
/// then.
pub async fn run(args: CountArgs, format: CountFormat) -> Result<()> {
    let report = count(args).await?;
    match format {
        CountFormat::Json => print_json(&report),
        CountFormat::Text => write_stdout(format_report(&report)),
    }
}

/// Count this host's sessions against the server (see the module
/// documentation).
///
/// # Errors
///
/// As [`run`].
pub async fn count(args: CountArgs) -> Result<CountReport> {
    if args.batch_size == 0 || args.batch_size > SESSION_IMPORT_HELD_MAX_KEYS {
        bail!("--batch-size must be 1 to {SESSION_IMPORT_HELD_MAX_KEYS}");
    }
    let config = crate::config::load_config(None, None, None).context("loading configuration")?;
    let import = ImportConfig::from_resolved(&config.resolved_json).map_err(|e| anyhow!(e))?;
    let server = args.server.clone().or_else(|| import.server.clone());
    let daemon = credentials::enrollment_daemon(&config.resolved_json)?;
    let access = crate::server_access::ServerAccessContext::from_config_result(&config);
    // The credential the import itself uses, so the lookup is keyed under the
    // origin node the import's registrations were.
    let target = credentials::resolve_target(server.as_deref(), &access, &daemon).await?;
    let device_id = crate::servers_proxy::this_device_id(&config)
        .map_err(|error| tracing::warn!("no device id for the count: {error:#}"))
        .ok();
    let ah_home = ah_agents::recorded_native_sessions::ah_home()
        .context("cannot determine the Agent Harbor home directory (set AH_HOME)")?;
    let state = ImportState::read_only(&ah_home.join("session-import"), &target.url)?;

    // The server as the user named it, so the dry run resolves it, and the
    // state it reads, exactly as the import does.
    let dry_run = run_upload(UploadArgs {
        server: server.clone(),
        all: true,
        agents: args.agents.clone(),
        dry_run: true,
        ..UploadArgs::default()
    })
    .await
    .context("enumerating this host's sessions (the import's dry run)")?;

    let mut markers = LocalMarkers::default();
    let mut local = Vec::new();
    for session in dry_run.sessions {
        match session.action {
            // `growing`: a session whose finalize the import deferred; the
            // server is asked about it like any other.
            SessionAction::Unchanged | SessionAction::WouldUpload | SessionAction::Growing
                if session.native_session_id.is_some() =>
            {
                local.push(session);
            }
            SessionAction::Excluded => markers.excluded += 1,
            _ => markers.unconvertible += 1,
        }
    }

    let held = lookup(&target.client, device_id, &local, args.batch_size).await?;
    let origin_host = local_host_name();
    let mut report = CountReport {
        schema: COUNT_SCHEMA,
        server: target.url.clone(),
        host: origin_host.clone(),
        origin_node: held.origin_node,
        totals: Counts::default(),
        agents: BTreeMap::new(),
        markers,
        missing_sample: Vec::new(),
        missing_sample_limit: args.missing_sample,
        requests: held.requests,
    };
    for (session, answer) in local.iter().zip(held.sessions) {
        let key = state_key(session);
        let retry = state.needs_retry(&key);
        if retry {
            report.markers.retry += 1;
        }
        let category = categorize(session, &answer, state.get(&key), &origin_host).await;
        report.totals.add(category);
        report
            .agents
            .entry(session.agent.as_str().to_string())
            .or_default()
            .add(category);
        if category == Category::Missing && report.missing_sample.len() < args.missing_sample {
            report.missing_sample.push(MissingSession {
                agent: session.agent,
                native_session_id: session.native_session_id.clone().unwrap_or_default(),
                path: session.path.clone(),
                store_session_id: session.store_session_id.clone(),
                retry,
            });
        }
    }
    Ok(report)
}

/// The server's answers for `sessions`, in their order, and how many
/// requests it took.
struct Held {
    origin_node: String,
    sessions: Vec<SessionImportHeld>,
    requests: u64,
}

/// Ask the server about `sessions` in batches of `batch_size`. A host with no
/// session still sends one empty batch, so the count proves the server
/// answers and learns the origin node.
async fn lookup(
    client: &ah_rest_client::RestClient,
    device_id: Option<String>,
    sessions: &[SessionResult],
    batch_size: usize,
) -> Result<Held> {
    let keys: Vec<SessionImportKey> = sessions
        .iter()
        .map(|session| SessionImportKey {
            agent: session.agent.as_str().to_string(),
            native_session_id: session.native_session_id.clone().unwrap_or_default(),
        })
        .collect();
    let mut held = Held {
        origin_node: String::new(),
        sessions: Vec::with_capacity(keys.len()),
        requests: 0,
    };
    let batches: Vec<Vec<SessionImportKey>> = if keys.is_empty() {
        vec![Vec::new()]
    } else {
        keys.chunks(batch_size).map(<[SessionImportKey]>::to_vec).collect()
    };
    for batch in batches {
        let asked = batch.len();
        let request = SessionImportHeldRequest {
            device_id: device_id.clone(),
            sessions: batch,
        };
        // The server admits 12 lookups a minute per credential; a `429` is
        // waited out and the batch asked again (§3 "Request limits of the
        // import routes").
        let response = paced("held lookup", || {
            client.session_import_held_with_retry_after(&request)
        })
        .await
        .map_err(|error| anyhow!("the server did not answer the held lookup: {error}"))?;
        held.requests += 1;
        if response.sessions.len() != asked {
            bail!(
                "the server answered {} of {asked} keys; no count is reported",
                response.sessions.len()
            );
        }
        if held.origin_node.is_empty() {
            held.origin_node = response.origin_node;
        } else if held.origin_node != response.origin_node {
            bail!(
                "the server looked the keys up under two origin nodes ({} and {})",
                held.origin_node,
                response.origin_node
            );
        }
        held.sessions.extend(response.sessions);
    }
    Ok(held)
}

/// Where `session` stands, given the server's `answer` and the import state
/// `prior` recorded for it (see the module documentation, "As it is now").
async fn categorize(
    session: &SessionResult,
    answer: &SessionImportHeld,
    prior: Option<&FileState>,
    origin_host: &str,
) -> Category {
    if !answer.held {
        return Category::Missing;
    }
    if answer.finalized != Some(true) {
        return if finalize_deferred(answer, prior) {
            Category::Growing
        } else {
            Category::UploadUnfinished
        };
    }
    // The dry run found the session as the state says (`unchanged`, or
    // `growing` with nothing for a real run to do): the state's values are
    // the session's, without converting it again.
    let holds_as_is = match session.action {
        SessionAction::Unchanged => true,
        SessionAction::Growing => session.detail.is_none(),
        _ => false,
    };
    let current = match (holds_as_is, prior) {
        (true, Some(prior)) => Some((
            CONVERTER_VERSION,
            prior.native_len,
            prior.native_sha256.clone(),
        )),
        _ => match convert_planned_session(
            session.agent,
            &session.path,
            session.store_session_id.as_deref(),
            origin_host.to_string(),
        )
        .await
        {
            Ok(converted) => Some((
                converted.provenance.converter_version,
                converted.covered.len(),
                converted.covered.sha256_hex(),
            )),
            // It converted in the dry run moments ago; if it does not now,
            // the file changed in between and the server's copy is not of it.
            Err(error) => {
                tracing::warn!(
                    "count: could not convert {} again: {error:#}",
                    session.path.display()
                );
                None
            }
        },
    };
    let is_current = current.is_some_and(|(converter_version, native_len, native_sha256)| {
        answer.converter_version == Some(converter_version)
            && answer.native_len == Some(native_len)
            && answer.native_sha256.as_deref() == Some(native_sha256.as_str())
    });
    if is_current {
        Category::HeldCurrent
    } else {
        Category::HeldOlder
    }
}

/// Whether the recording the server answered as not finalized is one whose
/// finalize the import deferred after uploading every frame of a growth: the
/// state records the deferral, and the server holds what the state says it
/// acknowledged (see the module documentation, "Growing").
fn finalize_deferred(answer: &SessionImportHeld, prior: Option<&FileState>) -> bool {
    let Some((prior, acknowledged_seq)) =
        prior.and_then(|prior| prior.deferred_at().map(|seq| (prior, seq)))
    else {
        return false;
    };
    answer.acknowledged_seq == Some(acknowledged_seq)
        && answer.converter_version == Some(prior.converter_version)
        && answer.native_len == Some(prior.native_len)
        && answer.native_sha256.as_deref() == Some(prior.native_sha256.as_str())
}

fn state_key(session: &SessionResult) -> StateKey {
    StateKey {
        agent: session.agent.as_str().to_string(),
        path: session.path.clone(),
        store_session_id: session.store_session_id.clone(),
    }
}

/// The report for a person: one line per agent and a total, the local
/// markers and the missing sample.
#[must_use]
pub fn format_report(report: &CountReport) -> String {
    let mut out = format!(
        "Server {} (origin node {}), host {}\n\n",
        report.server, report.origin_node, report.host
    );
    out.push_str(&format!(
        "{:<16} {:>8} {:>8} {:>8} {:>8} {:>10} {:>8}\n",
        "agent", "local", "current", "older", "growing", "unfinished", "missing"
    ));
    let row = |name: &str, counts: &Counts| {
        format!(
            "{name:<16} {:>8} {:>8} {:>8} {:>8} {:>10} {:>8}\n",
            counts.local,
            counts.held_current,
            counts.held_older,
            counts.growing,
            counts.upload_unfinished,
            counts.missing
        )
    };
    for (agent, counts) in &report.agents {
        out.push_str(&row(agent, counts));
    }
    out.push_str(&row("total", &report.totals));
    out.push_str("(growing: finalize deferred until the session file is quiet)\n");
    out.push_str(&format!(
        "\nLocal markers: {} failed upload(s) to retry, {} unconvertible, {} excluded\n",
        report.markers.retry, report.markers.unconvertible, report.markers.excluded
    ));
    if !report.missing_sample.is_empty() {
        out.push_str(&format!(
            "\nMissing ({} of {} shown):\n",
            report.missing_sample.len(),
            report.totals.missing
        ));
        for missing in &report.missing_sample {
            let store = missing
                .store_session_id
                .as_deref()
                .map(|id| format!("#{id}"))
                .unwrap_or_default();
            let retry = if missing.retry { " (retry)" } else { "" };
            out.push_str(&format!(
                "  {} {} {}{store}{retry}\n",
                missing.agent.as_str(),
                missing.native_session_id,
                missing.path.display()
            ));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session_import_upload::state::Unfinalized;

    /// A recording not finalized is growing only when the state recorded its
    /// deferral and the server holds what the state says it acknowledged.
    #[test]
    fn a_deferral_is_believed_only_when_the_server_matches_it() {
        let deferred = FileState {
            session_id: "s".to_string(),
            native_session_id: "n".to_string(),
            converter_version: CONVERTER_VERSION,
            native_len: 100,
            native_sha256: "a".repeat(64),
            finalized: false,
            unfinalized: Some(Unfinalized::Deferred {
                acknowledged_seq: 9,
            }),
            fingerprint: None,
            fingerprint_proves_unchanged: true,
            updated_at: chrono::Utc::now(),
        };
        let answer = SessionImportHeld {
            agent: "claude-code".to_string(),
            native_session_id: "n".to_string(),
            held: true,
            session_id: Some("s".to_string()),
            converter_version: Some(CONVERTER_VERSION),
            native_len: Some(100),
            native_sha256: Some("a".repeat(64)),
            recording_generation: Some(2),
            acknowledged_seq: Some(9),
            finalized: Some(false),
        };
        assert!(finalize_deferred(&answer, Some(&deferred)));
        assert!(!finalize_deferred(&answer, None), "no state: unfinished");
        for unfinished in [
            FileState {
                unfinalized: None,
                ..deferred.clone()
            },
            FileState {
                unfinalized: Some(Unfinalized::Growing),
                ..deferred.clone()
            },
        ] {
            assert!(
                !finalize_deferred(&answer, Some(&unfinished)),
                "{unfinished:?}"
            );
        }
        for differs in [
            SessionImportHeld {
                acknowledged_seq: Some(8),
                ..answer.clone()
            },
            SessionImportHeld {
                native_len: Some(120),
                ..answer.clone()
            },
            SessionImportHeld {
                native_sha256: Some("b".repeat(64)),
                ..answer.clone()
            },
        ] {
            assert!(!finalize_deferred(&differs, Some(&deferred)), "{differs:?}");
        }
    }

    #[test]
    fn counts_sum_into_local() {
        let mut counts = Counts::default();
        for category in [
            Category::HeldCurrent,
            Category::HeldOlder,
            Category::Growing,
            Category::UploadUnfinished,
            Category::Missing,
            Category::Missing,
        ] {
            counts.add(category);
        }
        assert_eq!(
            counts,
            Counts {
                local: 6,
                held_current: 1,
                held_older: 1,
                growing: 1,
                upload_unfinished: 1,
                missing: 2,
            }
        );
    }
}
