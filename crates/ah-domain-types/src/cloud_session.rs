// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The registry record of one **Claude Code for web cloud session**
//! (`specs/3rd-Party-Agents/Claude-Code-Web.md` § "Registry (CLD-AREQ1)";
//! requirement CLD-AREQ1, states CLD-AREQ2).
//!
//! One record per session, keyed by its session id. It is stored in two
//! places: the CLI's own `ah-local-db` database (the local fallback,
//! table `cloud_sessions`) and the hub's database (the same table, served
//! as `/api/v1/cloud-sessions`). This module holds the record's type, its
//! validation ([`CloudSessionRecord::validate`]) and the **one** merge rule
//! ([`merge_cloud_session`]) both stores apply, so two copies converge to
//! the same record wherever they meet. It lives here, beside the account
//! standing record, because the hub's store (`ah-local-db`) applies the
//! rule inside its write transaction and must not depend on the cloud API
//! client (`ah-claude-cloud`, which carries an HTTP client).
//!
//! **The merge** (spec § Registry, "Merge"):
//!
//! - Launch facts ([`LAUNCH_FACTS`]: `account`, `batch_id`, `task_key`,
//!   `launch_host`, `repo`, `revision`) are set once: an empty value takes
//!   the other side's value, a non-empty value is never replaced by an
//!   empty one, and two different non-empty values are a conflict
//!   ([`MergeConflict`]) that names the session and the field. A refused
//!   merge writes nothing, in either store.
//! - Observed facts (every other field except `branches`) come from the
//!   record with the higher `(last_event_seq, observed_at_ms)`; a tie is
//!   broken by a fixed order of the remaining observed fields, so the
//!   choice is the maximum of a total order.
//! - `branches` is the union of both sides, sorted and without duplicates.
//!
//! Each part is a semilattice join, so with conflicts refused the merge is
//! commutative, associative and idempotent.
//!
//! No field holds a secret: the record has no credential field, and the
//! free-text fields are refused when they look like one
//! ([`CloudSessionRecord::validate`]).

use std::cmp::Ordering;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// The most records one `POST /api/v1/cloud-sessions` carries (spec
/// § Registry, "Hub store").
pub const CLOUD_SESSIONS_MAX_RECORDS: usize = 500;

/// The hub's collection route, relative to `/api/v1`: `GET` lists records
/// (filters `account`, `batch_id`, `state`), `POST` merges a
/// [`CloudSessionsExchange`] and answers the merged records of the batch.
pub const CLOUD_SESSIONS_PATH: &str = "/cloud-sessions";

/// The longest session id, in characters.
pub const MAX_SESSION_ID_CHARS: usize = 128;
/// The longest `url`, in characters.
pub const MAX_URL_CHARS: usize = 2_048;
/// The longest launch fact, branch name or `worker_status`, in characters.
pub const MAX_FACT_CHARS: usize = 256;
/// The longest `title` or `status_line`, in characters.
pub const MAX_TEXT_CHARS: usize = 500;
/// The longest `state_detail`, in characters (a pending command fits).
pub const MAX_STATE_DETAIL_CHARS: usize = 2_000;
/// The most branches one record lists.
pub const MAX_BRANCHES: usize = 100;

/// The launch facts, in the order the merge checks them (spec § Registry,
/// "Merge"). A conflict names the first one that differs.
pub const LAUNCH_FACTS: [&str; 6] = [
    "account",
    "batch_id",
    "task_key",
    "launch_host",
    "repo",
    "revision",
];

/// The `/api/v1` path of one record.
pub fn cloud_session_path(session_id: &str) -> String {
    format!("{CLOUD_SESSIONS_PATH}/{session_id}")
}

/// Whether `id` is a cloud session id: `^(?:session|cse)_[A-Za-z0-9_-]+$`
/// (spec § Request shapes), at most [`MAX_SESSION_ID_CHARS`] long. Only such
/// an id is stored, and only such an id is interpolated into a path.
pub fn is_session_id(id: &str) -> bool {
    let rest = id.strip_prefix("session_").or_else(|| id.strip_prefix("cse_"));
    id.len() <= MAX_SESSION_ID_CHARS
        && rest.is_some_and(|rest| {
            !rest.is_empty()
                && rest.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        })
}

/// A cloud session's state (spec § States (CLD-AREQ2)). The same names as
/// `ah_claude_cloud::state::CloudState`, which derives them from the API;
/// the CLI converts by name ([`Self::parse`] of `CloudState::as_str`), so
/// neither store depends on the API client. Serialized kebab-case; the
/// declaration order is the merge's tie-break order.
#[derive(
    Debug,
    Clone,
    Copy,
    Default,
    PartialEq,
    Eq,
    Hash,
    PartialOrd,
    Ord,
    Serialize,
    Deserialize,
    JsonSchema,
)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "kebab-case")]
pub enum CloudSessionState {
    /// The worker runs (or the session is still starting).
    Running,
    /// A tool approval is pending.
    WaitingApproval,
    /// A rate-limit window stopped the last turn.
    WaitingLimit,
    /// The attach-repository approval is pending.
    WaitingGithub,
    /// Idle with no pending request.
    Idle,
    /// Idle, and a branch (the delivered outcome) was pushed.
    Finished,
    /// Archived.
    Archived,
    /// Failed.
    Failed,
    /// The API answered values the mapping does not know; `state_detail`
    /// names the field and the value.
    #[default]
    Unknown,
}

impl CloudSessionState {
    /// Every state, in the spec's order.
    pub const ALL: [Self; 9] = [
        Self::Running,
        Self::WaitingApproval,
        Self::WaitingLimit,
        Self::WaitingGithub,
        Self::Idle,
        Self::Finished,
        Self::Archived,
        Self::Failed,
        Self::Unknown,
    ];

    /// The stored and serialized spelling.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::WaitingApproval => "waiting-approval",
            Self::WaitingLimit => "waiting-limit",
            Self::WaitingGithub => "waiting-github",
            Self::Idle => "idle",
            Self::Finished => "finished",
            Self::Archived => "archived",
            Self::Failed => "failed",
            Self::Unknown => "unknown",
        }
    }

    /// The state spelled `text`, if any.
    pub fn parse(text: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|state| state.as_str() == text)
    }
}

impl std::fmt::Display for CloudSessionState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// One cloud session's registry record (spec § Registry, the field table).
/// Empty strings and `None` mean "not known"; [`merge_cloud_session`] fills
/// them from the other copy.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct CloudSessionRecord {
    // Identity.
    /// The session id (`session_…` or `cse_…`, [`is_session_id`]).
    pub session_id: String,
    /// The session's web URL (an observed fact).
    #[serde(default)]
    pub url: String,
    /// The account label it runs under (a launch fact).
    #[serde(default)]
    pub account: String,

    // Repository.
    /// The repository (a launch fact).
    #[serde(default)]
    pub repo: String,
    /// The revision it started from (a launch fact).
    #[serde(default)]
    pub revision: String,
    /// The branches it pushed: sorted, without duplicates.
    #[serde(default)]
    pub branches: Vec<String>,

    // Batch.
    /// The batch it belongs to (a launch fact).
    #[serde(default)]
    pub batch_id: String,
    /// The issue or task key it works on (a launch fact).
    #[serde(default)]
    pub task_key: String,
    /// The host that launched it (a launch fact).
    #[serde(default)]
    pub launch_host: String,

    // State (observed facts).
    /// The CLD-AREQ2 state.
    #[serde(default)]
    pub state: CloudSessionState,
    /// The pending action (tool and command) or the cause of `unknown`;
    /// empty for none.
    #[serde(default)]
    pub state_detail: String,
    /// The API's `worker_status`, as answered.
    #[serde(default)]
    pub worker_status: String,
    /// The session's status line.
    #[serde(default)]
    pub status_line: String,
    /// The session's title.
    #[serde(default)]
    pub title: String,

    // Times (Unix milliseconds; observed facts).
    /// When the session was created.
    #[serde(default)]
    pub created_at_ms: Option<i64>,
    /// When its newest event happened.
    #[serde(default)]
    pub last_event_at_ms: Option<i64>,
    /// When this record's facts were read from the API.
    pub observed_at_ms: i64,

    // Events (observed fact).
    /// The highest event `sequence_num` read; `None` before any event was
    /// read.
    #[serde(default)]
    pub last_event_seq: Option<i64>,
}

/// Two copies of a session that the merge refuses: two different values of
/// one launch fact, or two different session ids. Names the session and the
/// field, never the values.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("cloud session {session_id}: two different values of {field}; nothing was written")]
pub struct MergeConflict {
    /// The session (the first copy's id when the ids differ).
    pub session_id: String,
    /// The field: one of [`LAUNCH_FACTS`], or `session_id`.
    pub field: &'static str,
}

/// Why a record may not be stored. Names the session (when it is a valid
/// id) and the field, never the field's value.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("cloud session {session_id}: {field} {reason}")]
pub struct InvalidRecord {
    /// The session id, or `(invalid)` when the id itself is refused.
    pub session_id: String,
    /// The refused field.
    pub field: &'static str,
    /// Why.
    pub reason: String,
}

impl CloudSessionRecord {
    /// The launch facts as `(name, value)`, in [`LAUNCH_FACTS`] order.
    fn launch_facts(&self) -> [(&'static str, &str); 6] {
        [
            ("account", &self.account),
            ("batch_id", &self.batch_id),
            ("task_key", &self.task_key),
            ("launch_host", &self.launch_host),
            ("repo", &self.repo),
            ("revision", &self.revision),
        ]
    }

    /// The order the observed facts are chosen by: `(last_event_seq,
    /// observed_at_ms)` first, then every remaining observed field in a fixed
    /// order, so that two different observations never tie.
    fn observed_precedence(&self, other: &Self) -> Ordering {
        self.last_event_seq
            .cmp(&other.last_event_seq)
            .then_with(|| self.observed_at_ms.cmp(&other.observed_at_ms))
            .then_with(|| self.state.cmp(&other.state))
            .then_with(|| self.state_detail.cmp(&other.state_detail))
            .then_with(|| self.worker_status.cmp(&other.worker_status))
            .then_with(|| self.status_line.cmp(&other.status_line))
            .then_with(|| self.title.cmp(&other.title))
            .then_with(|| self.last_event_at_ms.cmp(&other.last_event_at_ms))
            .then_with(|| self.created_at_ms.cmp(&other.created_at_ms))
            .then_with(|| self.url.cmp(&other.url))
    }

    /// Check that the record may be stored: a valid session id, every text
    /// field one line within its bound, no secret-looking free text, sorted
    /// unique branches, and non-negative times and sequence. The error names
    /// the field, never its value.
    pub fn validate(&self) -> Result<(), InvalidRecord> {
        let session_id = if is_session_id(&self.session_id) {
            self.session_id.clone()
        } else {
            return Err(InvalidRecord {
                session_id: "(invalid)".to_string(),
                field: "session_id",
                reason: "is not a cloud session id (`session_…` or `cse_…`)".to_string(),
            });
        };
        let refuse = |field: &'static str, reason: String| InvalidRecord {
            session_id: session_id.clone(),
            field,
            reason,
        };
        let mut texts: Vec<(&'static str, &str, usize)> = vec![("url", &self.url, MAX_URL_CHARS)];
        texts.extend(
            self.launch_facts()
                .into_iter()
                .map(|(field, value)| (field, value, MAX_FACT_CHARS)),
        );
        texts.extend([
            (
                "state_detail",
                self.state_detail.as_str(),
                MAX_STATE_DETAIL_CHARS,
            ),
            ("worker_status", self.worker_status.as_str(), MAX_FACT_CHARS),
            ("status_line", self.status_line.as_str(), MAX_TEXT_CHARS),
            ("title", self.title.as_str(), MAX_TEXT_CHARS),
        ]);
        for (field, value, max) in texts {
            one_line(value, max).map_err(|reason| refuse(field, reason))?;
        }
        for (field, value) in [
            ("state_detail", &self.state_detail),
            ("status_line", &self.status_line),
            ("title", &self.title),
            ("url", &self.url),
        ] {
            if let Some(found) = crate::secret_patterns::find_secrets(value).first() {
                return Err(refuse(
                    field,
                    format!(
                        "looks like it holds a secret ({}); the registry never stores one",
                        found.kind.label()
                    ),
                ));
            }
        }
        if self.branches.len() > MAX_BRANCHES {
            return Err(refuse(
                "branches",
                format!("lists more than {MAX_BRANCHES}"),
            ));
        }
        for branch in &self.branches {
            if branch.is_empty() {
                return Err(refuse("branches", "holds an empty name".to_string()));
            }
            one_line(branch, MAX_FACT_CHARS).map_err(|reason| refuse("branches", reason))?;
        }
        if self.branches.windows(2).any(|pair| pair[0] >= pair[1]) {
            return Err(refuse(
                "branches",
                "is not sorted without duplicates".to_string(),
            ));
        }
        for (field, value) in [
            ("created_at_ms", self.created_at_ms),
            ("last_event_at_ms", self.last_event_at_ms),
            ("observed_at_ms", Some(self.observed_at_ms)),
            ("last_event_seq", self.last_event_seq),
        ] {
            if value.is_some_and(|value| value < 0) {
                return Err(refuse(field, "is negative".to_string()));
            }
        }
        Ok(())
    }

    /// `branches` sorted and without duplicates, the form
    /// [`Self::validate`] requires.
    pub fn normalize_branches(&mut self) {
        self.branches.sort();
        self.branches.dedup();
    }
}

/// `value` is one line of at most `max` characters, with no control
/// character.
fn one_line(value: &str, max: usize) -> Result<(), String> {
    if value.chars().count() > max {
        return Err(format!("is longer than {max} characters"));
    }
    if value.chars().any(char::is_control) {
        return Err("is not one line (holds a control character)".to_string());
    }
    Ok(())
}

/// The one merge of two copies of a session's record, applied by the local
/// store and the hub's store inside the transaction that holds the row
/// (module docs). Refuses two different session ids, and two different
/// non-empty values of a launch fact ([`MergeConflict`]); the caller then
/// writes nothing.
pub fn merge_cloud_session(
    a: &CloudSessionRecord,
    b: &CloudSessionRecord,
) -> Result<CloudSessionRecord, MergeConflict> {
    if a.session_id != b.session_id {
        return Err(MergeConflict {
            session_id: a.session_id.clone(),
            field: "session_id",
        });
    }
    let mut launch = [
        String::new(),
        String::new(),
        String::new(),
        String::new(),
        String::new(),
        String::new(),
    ];
    for (slot, ((field, left), (_, right))) in
        launch.iter_mut().zip(a.launch_facts().into_iter().zip(b.launch_facts()))
    {
        *slot = match (left.is_empty(), right.is_empty()) {
            (_, true) => left.to_string(),
            (true, false) => right.to_string(),
            (false, false) if left == right => left.to_string(),
            (false, false) => {
                return Err(MergeConflict {
                    session_id: a.session_id.clone(),
                    field,
                });
            }
        };
    }
    let observed = if b.observed_precedence(a) == Ordering::Greater {
        b
    } else {
        a
    };
    let mut branches: Vec<String> = a.branches.iter().chain(&b.branches).cloned().collect();
    branches.sort();
    branches.dedup();
    let [account, batch_id, task_key, launch_host, repo, revision] = launch;
    Ok(CloudSessionRecord {
        session_id: a.session_id.clone(),
        url: observed.url.clone(),
        account,
        repo,
        revision,
        branches,
        batch_id,
        task_key,
        launch_host,
        state: observed.state,
        state_detail: observed.state_detail.clone(),
        worker_status: observed.worker_status.clone(),
        status_line: observed.status_line.clone(),
        title: observed.title.clone(),
        created_at_ms: observed.created_at_ms,
        last_event_at_ms: observed.last_event_at_ms,
        observed_at_ms: observed.observed_at_ms,
        last_event_seq: observed.last_event_seq,
    })
}

/// The body of `POST /api/v1/cloud-sessions` and its answer: the records to
/// merge, answered with the merged record of each session of the batch.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct CloudSessionsExchange {
    /// At most [`CLOUD_SESSIONS_MAX_RECORDS`].
    #[serde(default)]
    pub records: Vec<CloudSessionRecord>,
}

/// The filters of `GET /api/v1/cloud-sessions` and of the local store's
/// listing; an absent filter matches every record.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "utoipa", derive(utoipa::IntoParams, utoipa::ToSchema))]
#[cfg_attr(feature = "utoipa", into_params(parameter_in = Query))]
pub struct CloudSessionFilter {
    /// Only this account's sessions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<String>,
    /// Only this batch's sessions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub batch_id: Option<String>,
    /// Only sessions in this state.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<CloudSessionState>,
}

impl CloudSessionFilter {
    /// Whether `record` passes the filter.
    pub fn matches(&self, record: &CloudSessionRecord) -> bool {
        self.account.as_ref().is_none_or(|account| *account == record.account)
            && self.batch_id.as_ref().is_none_or(|batch| *batch == record.batch_id)
            && self.state.is_none_or(|state| state == record.state)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write as _;

    /// A per-test log file under `target/test-logs/ah-domain-types/`, as the
    /// account-standing tests keep theirs; its path and size are printed only
    /// when the test fails.
    struct TestLog {
        path: std::path::PathBuf,
        file: std::fs::File,
    }

    impl TestLog {
        fn new(name: &str) -> Self {
            let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../target/test-logs/ah-domain-types/cloud-session");
            std::fs::create_dir_all(&dir).expect("create cloud-session test log directory");
            let nonce = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("clock after epoch")
                .as_nanos();
            let path = dir.join(format!("{name}-{}-{nonce}.log", std::process::id()));
            let file = std::fs::OpenOptions::new()
                .create_new(true)
                .write(true)
                .open(&path)
                .expect("create unique cloud-session test log");
            Self { path, file }
        }

        fn record(&mut self, message: impl std::fmt::Display) {
            writeln!(self.file, "{message}").expect("write cloud-session test log");
        }
    }

    impl Drop for TestLog {
        fn drop(&mut self) {
            if std::thread::panicking() {
                let size = self.file.metadata().map(|meta| meta.len()).unwrap_or(0);
                let _ = writeln!(
                    std::io::stderr().lock(),
                    "test log: {} ({size} bytes)",
                    self.path.display()
                );
            }
        }
    }

    fn base() -> CloudSessionRecord {
        CloudSessionRecord {
            session_id: "session_01AbC".to_string(),
            url: "https://claude.ai/code/session_01AbC".to_string(),
            state: CloudSessionState::Running,
            worker_status: "running".to_string(),
            observed_at_ms: 1_000,
            ..CloudSessionRecord::default()
        }
    }

    #[test]
    fn cloud_session_launch_facts_are_set_once() {
        let mut log = TestLog::new("launch-facts-set-once");
        let launched = CloudSessionRecord {
            account: "work".to_string(),
            batch_id: "b1".to_string(),
            repo: "org/repo".to_string(),
            ..base()
        };
        let observed = CloudSessionRecord {
            task_key: "ISSUE-1".to_string(),
            last_event_seq: Some(9),
            ..base()
        };
        let merged = merge_cloud_session(&launched, &observed).expect("no conflict");
        log.record(format_args!("{merged:?}"));
        assert_eq!(
            merged.account, "work",
            "an empty value takes the other side's"
        );
        assert_eq!(merged.task_key, "ISSUE-1");
        assert_eq!(
            merged.repo, "org/repo",
            "a value is never replaced by an empty one"
        );
        assert_eq!(merged, merge_cloud_session(&observed, &launched).unwrap());
    }

    #[test]
    fn cloud_session_two_values_of_a_launch_fact_conflict() {
        let mut log = TestLog::new("launch-fact-conflict");
        for field in LAUNCH_FACTS {
            let set = |value: &str| {
                let mut record = base();
                let slot = match field {
                    "account" => &mut record.account,
                    "batch_id" => &mut record.batch_id,
                    "task_key" => &mut record.task_key,
                    "launch_host" => &mut record.launch_host,
                    "repo" => &mut record.repo,
                    "revision" => &mut record.revision,
                    _ => unreachable!(),
                };
                *slot = value.to_string();
                record
            };
            let conflict = merge_cloud_session(&set("one"), &set("two")).expect_err(field);
            log.record(format_args!("{conflict}"));
            assert_eq!(conflict.field, field);
            assert_eq!(conflict.session_id, "session_01AbC");
            assert!(!conflict.to_string().contains("one"), "never the values");
        }
        let mut other = base();
        other.session_id = "cse_other".to_string();
        assert_eq!(
            merge_cloud_session(&base(), &other).unwrap_err().field,
            "session_id"
        );
    }

    #[test]
    fn cloud_session_observed_facts_follow_the_event_sequence_then_the_read_time() {
        let mut log = TestLog::new("observed-facts-order");
        let newer_event = CloudSessionRecord {
            last_event_seq: Some(5),
            observed_at_ms: 1_000,
            state: CloudSessionState::Idle,
            ..base()
        };
        let later_read = CloudSessionRecord {
            last_event_seq: Some(4),
            observed_at_ms: 9_000,
            state: CloudSessionState::Failed,
            ..base()
        };
        let merged = merge_cloud_session(&later_read, &newer_event).unwrap();
        log.record(format_args!("{merged:?}"));
        assert_eq!(
            merged.state,
            CloudSessionState::Idle,
            "the sequence decides first"
        );
        let same_seq = CloudSessionRecord {
            last_event_seq: Some(5),
            observed_at_ms: 2_000,
            state: CloudSessionState::Finished,
            ..base()
        };
        assert_eq!(
            merge_cloud_session(&newer_event, &same_seq).unwrap().state,
            CloudSessionState::Finished,
            "then the read time"
        );
    }

    #[test]
    fn cloud_session_branches_are_the_union() {
        let a = CloudSessionRecord {
            branches: vec!["claude/a".to_string(), "claude/c".to_string()],
            ..base()
        };
        let b = CloudSessionRecord {
            branches: vec!["claude/b".to_string(), "claude/c".to_string()],
            ..base()
        };
        assert_eq!(
            merge_cloud_session(&a, &b).unwrap().branches,
            ["claude/a", "claude/b", "claude/c"]
        );
    }

    /// A universe covering every rule: launch facts empty, one value or a
    /// conflicting one; branch sets that overlap; sequences absent, equal and
    /// different; equal and different read times; and observations that tie
    /// on both and differ only in the remaining fields.
    fn universe() -> Vec<CloudSessionRecord> {
        let mut all = Vec::new();
        for account in ["", "work", "home"] {
            for branches in [&[][..], &["claude/x"][..], &["claude/x", "claude/y"][..]] {
                for (seq, observed_at_ms, state, title) in [
                    (None, 1, CloudSessionState::Running, "t"),
                    (Some(1), 1, CloudSessionState::Running, "t"),
                    (Some(1), 2, CloudSessionState::Idle, "t"),
                    (Some(1), 2, CloudSessionState::Idle, "u"),
                    (Some(2), 1, CloudSessionState::Finished, "t"),
                ] {
                    for repo in ["", "org/repo"] {
                        all.push(CloudSessionRecord {
                            account: account.to_string(),
                            repo: repo.to_string(),
                            branches: branches.iter().map(|b| b.to_string()).collect(),
                            last_event_seq: seq,
                            observed_at_ms,
                            state,
                            title: title.to_string(),
                            ..base()
                        });
                    }
                }
            }
        }
        all
    }

    /// With conflicts refused the merge is a semilattice join over the
    /// universe: commutative, associative and idempotent (spec § Registry,
    /// "Merge"). A refusal is order-independent too: both orders, and both
    /// groupings, refuse.
    #[test]
    fn cloud_session_merge_is_commutative_associative_and_idempotent() {
        let mut log = TestLog::new("merge-is-a-semilattice-join");
        let all = universe();
        log.record(format_args!("{} records in the universe", all.len()));
        let mut conflicts = 0usize;
        for a in &all {
            assert_eq!(merge_cloud_session(a, a).as_ref(), Ok(a), "idempotent");
            for b in &all {
                let ab = merge_cloud_session(a, b);
                let ba = merge_cloud_session(b, a);
                assert_eq!(ab, ba, "commutative, refusals included");
                for c in &all {
                    let left =
                        ab.as_ref().map_err(Clone::clone).and_then(|ab| merge_cloud_session(ab, c));
                    let right =
                        merge_cloud_session(b, c).and_then(|bc| merge_cloud_session(a, &bc));
                    match (&left, &right) {
                        (Ok(left), Ok(right)) => assert_eq!(left, right, "associative"),
                        (Err(_), Err(_)) => conflicts += 1,
                        _ => {
                            panic!("one grouping refused and the other did not: {left:?} {right:?}")
                        }
                    }
                }
            }
        }
        log.record(format_args!("{conflicts} refused triples"));
        assert!(conflicts > 0, "the universe exercises refusals");
    }

    #[test]
    fn cloud_session_validation_names_the_field_never_the_value() {
        let mut log = TestLog::new("validation");
        assert_eq!(base().validate(), Ok(()));
        let mut refused = |record: CloudSessionRecord| {
            let error = record.validate().expect_err("refused");
            log.record(format_args!("{error}"));
            error
        };
        let mut bad_id = base();
        bad_id.session_id = "../etc".to_string();
        assert_eq!(refused(bad_id).field, "session_id");
        let mut two_lines = base();
        two_lines.title = "one\ntwo".to_string();
        assert_eq!(refused(two_lines).field, "title");
        let mut long = base();
        long.account = "a".repeat(MAX_FACT_CHARS + 1);
        assert_eq!(refused(long).field, "account");
        let mut secret = base();
        secret.state_detail =
            "curl -H 'x-api-key: sk-ant-api03-AAAAAAAAAAAAAAAAAAAAAAAA'".to_string();
        let error = refused(secret);
        assert_eq!(error.field, "state_detail");
        assert!(!error.to_string().contains("sk-ant"), "never the value");
        let mut unsorted = base();
        unsorted.branches = vec!["b".to_string(), "a".to_string()];
        assert_eq!(refused(unsorted.clone()).field, "branches");
        unsorted.normalize_branches();
        assert_eq!(unsorted.validate(), Ok(()));
        let mut negative = base();
        negative.last_event_seq = Some(-1);
        assert_eq!(refused(negative).field, "last_event_seq");
        assert!(is_session_id("cse_a-b_C9"));
        assert!(!is_session_id("session_"));
        assert!(!is_session_id("session_a/b"));
    }

    #[test]
    fn cloud_session_states_round_trip_and_filters_match() {
        for state in CloudSessionState::ALL {
            let json = serde_json::to_string(&state).unwrap();
            assert_eq!(json, format!("\"{}\"", state.as_str()));
            assert_eq!(CloudSessionState::parse(state.as_str()), Some(state));
        }
        let record = CloudSessionRecord {
            account: "work".to_string(),
            batch_id: "b1".to_string(),
            ..base()
        };
        assert!(CloudSessionFilter::default().matches(&record));
        assert!(
            CloudSessionFilter {
                account: Some("work".to_string()),
                state: Some(CloudSessionState::Running),
                ..CloudSessionFilter::default()
            }
            .matches(&record)
        );
        assert!(
            !CloudSessionFilter {
                batch_id: Some("b2".to_string()),
                ..CloudSessionFilter::default()
            }
            .matches(&record)
        );
        let parsed: CloudSessionRecord =
            serde_json::from_str(r#"{"session_id":"session_x","observed_at_ms":5}"#).unwrap();
        assert_eq!(parsed.state, CloudSessionState::Unknown);
    }
}
