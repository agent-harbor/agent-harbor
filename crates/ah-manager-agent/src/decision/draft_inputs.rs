// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Two inputs of the Draft answer invocation that are read from stores, not
//! from the waiting item (`specs/Manager-Agent-Invocations.md` § Draft
//! answer): the asking session's `ah session status`, and the operator's
//! recent answers to the same session.
//!
//! Both are read from their records and never written by a model:
//!
//! - [`session_status_of`] renders the fields of `ah session status`
//!   (`specs/CLI/session.md` § ah session status) that the session record
//!   (`GET /api/v1/sessions/{id}`) holds. A field the record does not hold
//!   (the plan, the last landed commit, the stored summary) is left out
//!   rather than guessed.
//! - [`read_operator_answers`] reads the session's answered feedback requests
//!   from the feedback store and keeps the ones a person answered
//!   ([`answered_by_operator`]).

use ah_local_db::{
    Database, FeedbackRequestFilter, FeedbackRequestOrder, FeedbackRequestRecord,
    FeedbackRequestStore, FeedbackStatus, SessionDeliveryStore, SessionDeliveryStoreError,
    TenantContext,
};
use ah_rest_api_contract::Session;

/// How many of the operator's answers a Draft answer is shown by default.
pub const DEFAULT_OPERATOR_ANSWERS: usize = 5;

/// The longest text of one rendered field, in characters. A question or an
/// answer longer than this is cut, so one long answer cannot crowd the rest of
/// the injected context out.
const FIELD_CHARS: usize = 240;

/// The most answered requests of one session read to find the operator's.
/// The store's own ceiling is 10000; a session with more answered requests
/// than this is shown the newest of them.
const ANSWERED_READ_LIMIT: i64 = 500;

/// One answer the operator gave the session, as the feedback store records it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OperatorAnswer {
    /// The feedback-request id.
    pub request_id: String,
    /// The question the session asked.
    pub question: String,
    /// The answer: a string answer verbatim, a structured one as compact JSON.
    pub answer: String,
    /// The comment the operator added, if any.
    pub comment: Option<String>,
    /// When it was answered, as the store records it (ISO 8601).
    pub answered_at: Option<String>,
}

/// Why the operator's answers could not be read.
#[derive(Debug, thiserror::Error)]
pub enum DraftInputError {
    /// The feedback store could not be read.
    #[error("the feedback store could not be read: {0}")]
    Feedback(#[from] ah_local_db::Error),
    /// The durable delivery an answer went through could not be read.
    #[error("the answer's delivery could not be read: {0}")]
    Delivery(#[from] SessionDeliveryStoreError),
}

/// The asking session's `ah session status`, as far as its record holds it,
/// on one line: `goal`, `state`, `waiting_on`, `blockers`, the agent's
/// reported outcome and when the record last changed.
pub fn session_status_of(session: &Session) -> String {
    let activity = &session.activity;
    let goal = session
        .description
        .as_deref()
        .filter(|description| !description.trim().is_empty())
        .unwrap_or_else(|| session.task.prompt.lines().next().unwrap_or_default());
    let mut fields = vec![format!("goal: {}", one_line(goal))];

    let mut state = session.status.to_string();
    if let Some(activity_state) = &activity.state {
        state.push_str(&format!(" ({}", one_line(activity_state)));
        if let Some(since) = activity.state_since.and_then(epoch_ms_rfc3339) {
            state.push_str(&format!(" since {since}"));
        }
        state.push(')');
    }
    fields.push(format!("state: {state}"));

    // Only the operator wait is known from the record; the other kinds of
    // `waiting_on` need records the session does not carry.
    if activity.awaiting_input || activity.state.as_deref() == Some("waiting_on_operator") {
        fields.push("waiting_on: operator".to_string());
    }
    let mut blockers: Vec<String> = activity
        .checkpoint_blockers
        .iter()
        .flatten()
        .map(|blocker| one_line(blocker))
        .collect();
    if let Some(failure) = &activity.failure_reason {
        blockers.push(format!("failure: {}", one_line(failure)));
    }
    if !blockers.is_empty() {
        fields.push(format!("blockers: {}", blockers.join(", ")));
    }
    if let Some(outcome) = &activity.reported_outcome {
        fields.push(format!(
            "reported outcome: {} (the agent's claim)",
            one_line(outcome)
        ));
    }
    fields.push(format!("updated: {}", session.updated_at.to_rfc3339()));
    fields.join("; ")
}

/// The operator's `limit` most recent answers to `session_id`, newest first,
/// read from the feedback store.
///
/// An answer the Manager delivered is not the operator's and is left out
/// ([`answered_by_operator`]).
pub async fn read_operator_answers(
    db: &Database,
    tenant: &TenantContext,
    session_id: &str,
    limit: usize,
) -> Result<Vec<OperatorAnswer>, DraftInputError> {
    read_operator_answers_within(db, tenant, session_id, limit, ANSWERED_READ_LIMIT).await
}

/// [`read_operator_answers`], reading at most `read_limit` of the session's
/// answered requests.
async fn read_operator_answers_within(
    db: &Database,
    tenant: &TenantContext,
    session_id: &str,
    limit: usize,
    read_limit: i64,
) -> Result<Vec<OperatorAnswer>, DraftInputError> {
    let feedback = FeedbackRequestStore::for_database(db, tenant);
    // The store orders by answer time, newest first, before it applies the
    // read limit, so a session with more answered requests than the limit
    // keeps its newest answers, which are the ones a draft needs most. The
    // order is by `answered_at`, set once by the answer, not by `updated_at`,
    // which moves with delivery bookkeeping. Reading in that order also lets
    // the walk stop at `limit`, so an evaluation reads at most a few
    // deliveries, not one per answered request.
    let answered = feedback
        .list(&FeedbackRequestFilter {
            status: Some(FeedbackStatus::Answered),
            session_id: Some(session_id.to_string()),
            limit: Some(read_limit),
            order: FeedbackRequestOrder::NewestAnswered,
            ..FeedbackRequestFilter::default()
        })
        .await?;
    let deliveries = SessionDeliveryStore::for_database(db, tenant.org_id().as_str());
    let mut answers = Vec::new();
    for record in &answered {
        if answers.len() == limit {
            break;
        }
        if answered_by_operator(&deliveries, record).await? {
            answers.push(operator_answer(record));
        }
    }
    Ok(answers)
}

/// Whether a person, not the Manager, answered `record`.
///
/// An answer recorded without a durable delivery was recorded by the store
/// directly, which only a person's answer is (the feedback route's and the
/// voice ring's). An answer delivered to the session went through a durable
/// delivery whose last event is the delivered input: a person's answer is
/// delivered as user input, the Manager's as a log line attributed to the
/// Manager (`ah-rest-server` `session_delivery`, the same rule its context
/// accounting uses to count only human turns). A delivery that is no longer
/// on record cannot be attributed and is left out.
pub async fn answered_by_operator(
    deliveries: &SessionDeliveryStore<'_>,
    record: &FeedbackRequestRecord,
) -> Result<bool, SessionDeliveryStoreError> {
    let Some(operation_id) = &record.delivery_operation_id else {
        return Ok(true);
    };
    Ok(
        deliveries.get(operation_id).await?.is_some_and(|operation| {
            operation.events.last().is_some_and(|event| event.kind == "user_input")
        }),
    )
}

/// Render the operator's answers for `{{OPERATOR_ANSWERS}}`: one line each,
/// under the line that introduces them.
pub(crate) fn render_operator_answers(answers: &[OperatorAnswer]) -> String {
    if answers.is_empty() {
        return "(none)".to_string();
    }
    answers
        .iter()
        .map(|answer| {
            let mut line = format!(
                "\n  - fr {} ({}): {} -> {}",
                answer.request_id,
                answer.answered_at.as_deref().unwrap_or("time not recorded"),
                one_line(&answer.question),
                one_line(&answer.answer),
            );
            if let Some(comment) = answer.comment.as_deref().filter(|c| !c.trim().is_empty()) {
                line.push_str(&format!(" (comment: {})", one_line(comment)));
            }
            line
        })
        .collect()
}

fn operator_answer(record: &FeedbackRequestRecord) -> OperatorAnswer {
    let answer = match &record.response {
        Some(serde_json::Value::String(text)) => text.clone(),
        Some(other) => other.to_string(),
        None => String::new(),
    };
    OperatorAnswer {
        request_id: record.id.0.to_string(),
        question: record.question.clone(),
        answer,
        comment: record.response_comment.clone(),
        answered_at: record.answered_at.clone(),
    }
}

fn epoch_ms_rfc3339(ms: u64) -> Option<String> {
    chrono::DateTime::<chrono::Utc>::from_timestamp_millis(i64::try_from(ms).ok()?)
        .map(|time| time.to_rfc3339())
}

/// `text` on one line, cut to [`FIELD_CHARS`] characters.
fn one_line(text: &str) -> String {
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() <= FIELD_CHARS {
        return flat;
    }
    let mut cut: String = flat.chars().take(FIELD_CHARS).collect();
    cut.push('…');
    cut
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_local_db::{
        CreateFeedbackRequestParams, CreateTaskParams, FeedbackType, TaskId, TaskStore,
    };

    /// A session with more answered requests than the read limit is shown its
    /// newest answers, newest first, even though the store's natural order
    /// (creation, which is also id order) differs from the order they were
    /// answered in. Runs against the real migrated schema (in-memory SQLite);
    /// nothing is mocked.
    #[tokio::test]
    async fn the_newest_answers_survive_the_read_limit() {
        let db = Database::open_in_memory().await.expect("open the database");
        let tenant = TenantContext::default();
        TaskStore::new(db.pool(), &tenant)
            .create(&CreateTaskParams {
                id: Some(TaskId("task".to_string())),
                prompt: "port the cache".to_string(),
                workspace_path: None,
                created_by_user_id: None,
            })
            .await
            .expect("create the task");
        let feedback = FeedbackRequestStore::for_database(&db, &tenant);
        let mut ids = Vec::new();
        for n in 0..6 {
            let record = feedback
                .create(&CreateFeedbackRequestParams {
                    task_id: "task".to_string(),
                    feedback_type: FeedbackType::Question,
                    question: format!("q{n}"),
                    options: None,
                    attachments: None,
                    context: None,
                    session_id: Some("session".to_string()),
                    content_dir: None,
                    timeout: None,
                    expires_at: None,
                    origin: None,
                    questions: None,
                })
                .await
                .expect("create a request");
            ids.push(record.id);
        }
        // Answered in an order unrelated to creation; the store stamps
        // `answered_at` at millisecond resolution, so the pauses keep the
        // answer times distinct.
        for n in [3, 0, 5, 1, 4, 2] {
            feedback
                .respond(ids[n], serde_json::json!(format!("a{n}")), None, None)
                .await
                .expect("answer a request");
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }

        // Newest answered: q2, q4, q1, q5, q0, q3. Creation order would have
        // read q5, q4, q3, q2 under the limit of four, and dropped q1.
        let answers = read_operator_answers_within(&db, &tenant, "session", 3, 4)
            .await
            .expect("read the answers");
        let questions: Vec<_> = answers.iter().map(|a| a.question.as_str()).collect();
        assert_eq!(questions, ["q2", "q4", "q1"]);
        let answers: Vec<_> = answers.iter().map(|a| a.answer.as_str()).collect();
        assert_eq!(answers, ["a2", "a4", "a1"]);
    }

    #[test]
    fn one_line_flattens_and_cuts() {
        assert_eq!(one_line("a\n  b\tc"), "a b c");
        let long = "x".repeat(FIELD_CHARS + 10);
        let cut = one_line(&long);
        assert_eq!(cut.chars().count(), FIELD_CHARS + 1);
        assert!(cut.ends_with('…'));
    }

    #[test]
    fn answers_render_one_line_each_with_the_comment() {
        let rendered = render_operator_answers(&[OperatorAnswer {
            request_id: "7".into(),
            question: "Which DB?\nPick one.".into(),
            answer: "SQLite".into(),
            comment: Some("for now".into()),
            answered_at: Some("2026-12-01T10:00:00.000Z".into()),
        }]);
        assert_eq!(
            rendered,
            "\n  - fr 7 (2026-12-01T10:00:00.000Z): Which DB? Pick one. -> SQLite (comment: for now)"
        );
        assert_eq!(render_operator_answers(&[]), "(none)");
    }

    /// No more answered requests than the read limit are read: with three
    /// answered and a read limit of two, the oldest answer is not shown,
    /// although `limit` would have room for it.
    #[tokio::test]
    async fn no_more_answered_requests_than_the_read_limit_are_read() {
        let db = Database::open_in_memory().await.expect("open the database");
        let tenant = TenantContext::default();
        TaskStore::new(db.pool(), &tenant)
            .create(&CreateTaskParams {
                id: Some(TaskId("task".to_string())),
                prompt: "port the cache".to_string(),
                workspace_path: None,
                created_by_user_id: None,
            })
            .await
            .expect("create the task");
        let feedback = FeedbackRequestStore::for_database(&db, &tenant);
        for n in 0..3 {
            let record = feedback
                .create(&CreateFeedbackRequestParams {
                    task_id: "task".to_string(),
                    feedback_type: FeedbackType::Question,
                    question: format!("q{n}"),
                    options: None,
                    attachments: None,
                    context: None,
                    session_id: Some("session".to_string()),
                    content_dir: None,
                    timeout: None,
                    expires_at: None,
                    origin: None,
                    questions: None,
                })
                .await
                .expect("create a request");
            feedback
                .respond(record.id, serde_json::json!(format!("a{n}")), None, None)
                .await
                .expect("answer the request");
            // Distinct millisecond answer times keep the order well defined.
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }

        let answers = read_operator_answers_within(&db, &tenant, "session", 5, 2)
            .await
            .expect("read the answers");
        let questions: Vec<_> = answers.iter().map(|a| a.question.as_str()).collect();
        assert_eq!(questions, ["q2", "q1"]);
    }
}
