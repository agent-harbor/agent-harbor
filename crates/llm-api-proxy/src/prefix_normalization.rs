// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The production **prefix-normalization** stage (`specs/Active-Proxy.md`
//! § "Prefix normalization (Manager forks)"; `specs/Manager-Agent.md`
//! `FM-AREQ37`).
//!
//! A Manager fork's requests can differ from its baseline's early on, in
//! details that carry no meaning for the Manager's question; the provider's
//! prompt cache is keyed by the exact prefix, so one such detail makes the fork
//! write everything after it again. This stage rewrites the details its
//! [`PrefixNormalizationSpec`] names back to the baseline's, before the request
//! is forwarded. It is off unless the launcher enabled it for the session, and
//! a session's stage applies only the rules its spec names.
//!
//! The rules (each recognised by its shape, never by who sent the request: an
//! in-process fork shares its parent's credentials and process):
//!
//! - [`PrefixRule::AgyConversationId`]. An agy conversation's system
//!   instruction names its own `Conversation ID: <uuid>` and its artifact
//!   directory, which holds the same id, so a `ForkConversation` fork's system
//!   instruction differs from its parent's, and a Gemini prefix starts there.
//!   The stage remembers, per system instruction with its id masked, the
//!   first id it saw, and gives a later conversation with the same instruction
//!   that id back, in the system instruction only. Measured with agy 1.5.5
//!   (`specs/Manager-Agent.md` § Results (2026-11-14) and (2026-11-15)).
//! - [`PrefixRule::AgyForkNotice`]. A `ForkConversation` fork sends one more
//!   user turn than its parent, right before its own question: a
//!   `<SYSTEM_MESSAGE>` holding a `<fork_notice>` that the conversation was
//!   branched and its artifact directory moved (about 300 tokens; measured on
//!   agy 1.4.7 and 1.5.5, § Results (2026-11-15)). Continuing forward never
//!   sends it. A Manager fork answers one question and makes no artifacts, so
//!   the stage drops the turn. A turn is the notice only when it is a `user`
//!   turn of text parts alone whose text holds a whole `<fork_notice>` element
//!   and a `<SYSTEM_MESSAGE>`; anything else (an operator quoting a notice, a
//!   model turn, a turn with a file) is kept.
//!
//! The model then sees the baseline's conversation id and no notice of the
//! fork, which is why only a Manager launch whose forks write no artifacts
//! enables it.
//!
//! **Audit.** Every rewrite is recorded in the session's synthesized-turn
//! ledger (`<out-dir>/synthesized-turns.jsonl`; in fleet mode the capture
//! session's) as a `prefix_normalization` record before the rewritten request
//! is forwarded: the rules applied, the ids replaced and the number of turns
//! dropped, never request content. A rewrite the ledger cannot record is not
//! made: the request is forwarded as the agent sent it. The first conversation
//! id remembered for a system instruction is recorded too, so the audit can
//! name the baseline a later rewrite restored.
//!
//! The rules' memory lives in the stage, so one stage must see the baseline
//! and its forks: the long-lived agent host runs them in one agent process
//! behind one capture wrapper (`specs/Manager-Agent.md` § "The long-lived ACP
//! agent host"). A stage that is built anew (a restarted wrapper) remembers
//! nothing, and the first conversation it sees becomes the baseline of its
//! system instruction.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

use ah_domain_types::prefix_normalization::{PrefixNormalizationSpec, PrefixRule};
use anyhow::{Context as _, Result};
use regex::Regex;
use serde_json::{Value, json};
use sha2::Digest as _;

use crate::monitor_bootstrap::SynthesizedTurnLedger;

/// The ledger record kind of a rewrite and of a remembered baseline.
pub const LEDGER_KIND: &str = "prefix_normalization";

/// The ledger origin of a rewrite: Agent Harbor changed what the agent sent.
pub const LEDGER_ORIGIN: &str = "agent_harbor_rewritten";

/// The most system instructions the agy conversation-id rule remembers. A
/// Manager's agy process holds one baseline per conversation scope, so a
/// handful is normal; past the bound a new instruction is neither remembered
/// nor rewritten, so a misbehaving client cannot grow the stage without
/// limit.
const MAX_AGY_BASELINES: usize = 256;

/// What the stage did to one request.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Outcome {
    /// Rules that rewrote the request.
    pub rewrote: Vec<PrefixRule>,
    /// The agy conversation id this request's system instruction was
    /// remembered with, when it was the first seen for that instruction.
    pub remembered_id: Option<String>,
    /// For [`PrefixRule::AgyConversationId`]: the id replaced and the
    /// baseline id put in its place.
    pub replaced_id: Option<(String, String)>,
    /// For [`PrefixRule::AgyForkNotice`]: how many notice turns were dropped.
    pub dropped_turns: usize,
    /// The memory key [`Self::remembered_id`] was stored under, so
    /// [`PrefixNormalizer::record`] can forget a baseline it could not audit.
    remembered_key: Option<String>,
}

impl Outcome {
    /// Whether the request body changed.
    pub fn changed(&self) -> bool {
        !self.rewrote.is_empty()
    }
}

/// One session's prefix-normalization stage.
#[derive(Debug)]
pub struct PrefixNormalizer {
    spec: PrefixNormalizationSpec,
    ledger: Arc<SynthesizedTurnLedger>,
    /// [`PrefixRule::AgyConversationId`]: the first id seen, per SHA-256 of
    /// the system instruction's text with that id masked.
    agy_baselines: Mutex<HashMap<String, String>>,
    /// Whether the [`MAX_AGY_BASELINES`] warning was logged.
    warned_full: std::sync::atomic::AtomicBool,
}

impl PrefixNormalizer {
    /// The stage for `spec` (validated here), recording in `ledger`. A ledger
    /// is required: a rewrite that cannot be audited is not made, so a stage
    /// without one would do nothing.
    pub fn new(spec: PrefixNormalizationSpec, ledger: Arc<SynthesizedTurnLedger>) -> Result<Self> {
        let spec = spec.validated().context("the prefix-normalization spec is invalid")?;
        Ok(Self {
            spec,
            ledger,
            agy_baselines: Mutex::new(HashMap::new()),
            warned_full: std::sync::atomic::AtomicBool::new(false),
        })
    }

    /// The spec in force.
    pub fn spec(&self) -> &PrefixNormalizationSpec {
        &self.spec
    }

    /// Apply the spec's rules to `payload`, in place, and say what changed.
    /// Nothing is recorded: [`Self::record`] does that, before the rewritten
    /// body is forwarded.
    pub fn normalize(&self, payload: &mut Value) -> Outcome {
        let mut outcome = Outcome::default();
        if self.spec.applies(PrefixRule::AgyConversationId) {
            self.agy_conversation_id(payload, &mut outcome);
        }
        if self.spec.applies(PrefixRule::AgyForkNotice) {
            agy_fork_notice(payload, &mut outcome);
        }
        outcome
    }

    /// Record `outcome` for a request to `target` (its path; a query is not
    /// recorded) in the session's ledger. Records nothing for an outcome that
    /// neither rewrote nor remembered anything. Fails only when the ledger
    /// cannot record it, in which case a rewrite must not be forwarded.
    pub fn record(&self, target: &str, outcome: &Outcome) -> Result<()> {
        if !outcome.changed() && outcome.remembered_id.is_none() {
            return Ok(());
        }
        let mut record = json!({
            "kind": LEDGER_KIND,
            "origin": LEDGER_ORIGIN,
            "target": target.split('?').next().unwrap_or(target),
            "rewrote": outcome.rewrote.iter().map(|rule: &PrefixRule| rule.as_str()).collect::<Vec<&str>>(),
            "at_ms": std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |elapsed| u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX)),
        });
        if let Some(id) = &outcome.remembered_id {
            record["baseline_conversation_id"] = json!(id);
        }
        if let Some((from, to)) = &outcome.replaced_id {
            record["replaced_conversation_id"] = json!({"from": from, "to": to});
        }
        if outcome.dropped_turns > 0 {
            record["dropped_turns"] = json!(outcome.dropped_turns);
        }
        let appended = self.ledger.append(&record);
        if appended.is_err() {
            // A baseline the audit cannot name is not kept: a later request
            // with the same instruction becomes the baseline instead, and its
            // record names it.
            if let (Some(key), Ok(mut baselines)) =
                (&outcome.remembered_key, self.agy_baselines.lock())
            {
                baselines.remove(key);
            }
        }
        appended
    }

    /// [`PrefixRule::AgyConversationId`] (module docs).
    fn agy_conversation_id(&self, payload: &mut Value, outcome: &mut Outcome) {
        static ID: OnceLock<Regex> = OnceLock::new();
        let id_re = ID.get_or_init(|| {
            Regex::new(
                r"Conversation ID: ([0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12})",
            )
            .expect("static regex")
        });
        let Some(mut texts) = system_instruction_texts(payload) else {
            return;
        };
        let joined: String = texts.iter().map(|text| text.as_str().unwrap_or("")).collect();
        let Some(id) = id_re.captures(&joined).map(|captures| captures[1].to_string()) else {
            return;
        };
        let key = hex::encode(sha2::Sha256::digest(
            joined.replace(&id, "<conversation-id>").as_bytes(),
        ));
        let baseline = {
            let Ok(mut baselines) = self.agy_baselines.lock() else {
                return;
            };
            match baselines.get(&key) {
                Some(baseline) => baseline.clone(),
                None if baselines.len() >= MAX_AGY_BASELINES => {
                    if !self.warned_full.swap(true, std::sync::atomic::Ordering::SeqCst) {
                        tracing::warn!(
                            component = "llm-api-proxy",
                            operation = "prefix_normalization",
                            limit = MAX_AGY_BASELINES,
                            "agy conversation-id rule is full: a new system instruction is \
                             neither remembered nor rewritten from now on"
                        );
                    }
                    return;
                }
                None => {
                    baselines.insert(key.clone(), id.clone());
                    outcome.remembered_id = Some(id);
                    outcome.remembered_key = Some(key);
                    return;
                }
            }
        };
        if baseline == id {
            return;
        }
        for text in texts.iter_mut() {
            if let Some(value) = text.as_str().filter(|value| value.contains(&id)) {
                **text = Value::String(value.replace(&id, &baseline));
            }
        }
        outcome.rewrote.push(PrefixRule::AgyConversationId);
        outcome.replaced_id = Some((id, baseline));
    }
}

/// The text values of a Gemini system instruction, in the Cloud Code envelope
/// agy sends (`request.systemInstruction`) or a bare Gemini body
/// (`systemInstruction`).
fn system_instruction_texts(payload: &mut Value) -> Option<Vec<&mut Value>> {
    let instruction = if payload.pointer("/request/systemInstruction").is_some() {
        payload.pointer_mut("/request/systemInstruction")?
    } else {
        payload.get_mut("systemInstruction")?
    };
    let parts = instruction.get_mut("parts")?.as_array_mut()?;
    Some(parts.iter_mut().filter_map(|part| part.get_mut("text")).collect())
}

/// [`PrefixRule::AgyForkNotice`] (module docs): drop every notice turn of the
/// request's Gemini `contents`, wherever it stands. The fork's first request
/// has it right before the question, but its later requests (a tool loop, a
/// second question) carry it deeper in their history; dropping it only in the
/// first would make the fork's own later requests miss the cache entry its
/// first wrote.
fn agy_fork_notice(payload: &mut Value, outcome: &mut Outcome) {
    let contents = if payload.pointer("/request/contents").is_some() {
        payload.pointer_mut("/request/contents")
    } else {
        payload.get_mut("contents")
    };
    let Some(contents) = contents.and_then(Value::as_array_mut) else {
        return;
    };
    let before = contents.len();
    contents.retain(|turn| !is_fork_notice(turn));
    let dropped = before - contents.len();
    if dropped > 0 {
        outcome.rewrote.push(PrefixRule::AgyForkNotice);
        outcome.dropped_turns = dropped;
    }
}

/// Whether `turn` is agy's fork notice: a `user` turn whose parts are all
/// text (a `thoughtSignature` beside the text is allowed) and whose text
/// holds a whole `<fork_notice>` element and a `<SYSTEM_MESSAGE>`.
fn is_fork_notice(turn: &Value) -> bool {
    if turn.get("role").and_then(Value::as_str) != Some("user") {
        return false;
    }
    let Some(parts) = turn.get("parts").and_then(Value::as_array).filter(|parts| !parts.is_empty())
    else {
        return false;
    };
    let mut text = String::new();
    for part in parts {
        let only_text = part
            .as_object()
            .is_some_and(|part| part.keys().all(|key| key == "text" || key == "thoughtSignature"));
        match part.get("text").and_then(Value::as_str) {
            Some(value) if only_text => text.push_str(value),
            _ => return false,
        }
    }
    let element = text
        .find("<fork_notice>")
        .is_some_and(|start| text[start..].contains("</fork_notice>"));
    element && text.contains("<SYSTEM_MESSAGE>")
}

#[cfg(test)]
mod tests {
    use super::*;

    const PARENT: &str = "11111111-2222-3333-4444-555555555555";
    const FORK: &str = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";

    fn stage(spec: PrefixNormalizationSpec) -> (tempfile::TempDir, PrefixNormalizer) {
        let dir = tempfile::tempdir().expect("tempdir");
        let ledger = SynthesizedTurnLedger::open(&dir.path().join("synthesized-turns.jsonl"))
            .expect("ledger");
        let stage = PrefixNormalizer::new(spec, Arc::new(ledger)).expect("stage");
        (dir, stage)
    }

    fn ledger(dir: &tempfile::TempDir) -> Vec<Value> {
        std::fs::read_to_string(dir.path().join("synthesized-turns.jsonl"))
            .unwrap_or_default()
            .lines()
            .map(|line| serde_json::from_str(line).expect("a JSON record"))
            .collect()
    }

    fn agy_request(id: &str, question: &str) -> Value {
        json!({
            "project": "p",
            "model": "m",
            "request": {
                "systemInstruction": {"role": "user", "parts": [
                    {"text": "You are agy.\n"},
                    {"text": format!("Conversation ID: {id}\nArtifacts: /home/u/.gemini/brain/{id}\n")}
                ]},
                "contents": [{"role": "user", "parts": [{"text": question}]}]
            }
        })
    }

    /// agy's fork notice as agy 1.4.7 sends it (the directories shortened).
    fn fork_notice_turn() -> Value {
        json!({"role": "user", "parts": [{"text": format!(
            "The following is a <SYSTEM_MESSAGE> not actually sent by the user. It is provided \
             by the system as important information to pay attention to.\n\n<SYSTEM_MESSAGE>\n\
             <fork_notice>\nThis conversation was branched from a previous conversation \
             (ID: {PARENT}).\n\nYour active artifact directory has changed:\n- Old artifact \
             directory (referenced in past steps): /h/brain/{PARENT}\n- New artifact directory \
             (use for all new work): /h/brain/{FORK}\n</fork_notice>\n</SYSTEM_MESSAGE>"
        )}]})
    }

    /// A fork's request: the parent's turn and answer, the notice, then the
    /// fork's question.
    fn agy_fork_request() -> Value {
        let mut fork = agy_request(FORK, "journal");
        let contents = fork["request"]["contents"].as_array_mut().expect("contents");
        contents.push(json!({"role": "model", "parts": [{"text": "Noted."}]}));
        contents.push(fork_notice_turn());
        contents
            .push(json!({"role": "user", "parts": [{"text": "Event: which tasks are blocked?"}]}));
        fork
    }

    #[test]
    fn an_agy_fork_gets_its_baselines_conversation_id_back_and_the_ledger_names_both() {
        let (dir, stage) = stage(PrefixNormalizationSpec::agy_in_process_fork());
        let mut parent = agy_request(PARENT, "first");
        let parent_before = parent.clone();
        let outcome = stage.normalize(&mut parent);
        assert_eq!(outcome.remembered_id.as_deref(), Some(PARENT));
        assert!(!outcome.changed());
        assert_eq!(parent, parent_before, "the baseline is forwarded unchanged");
        stage
            .record("/v1internal:streamGenerateContent?alt=sse", &outcome)
            .expect("recorded");

        let mut fork = agy_request(FORK, "question");
        let outcome = stage.normalize(&mut fork);
        assert_eq!(outcome.rewrote, [PrefixRule::AgyConversationId]);
        assert_eq!(outcome.replaced_id, Some((FORK.into(), PARENT.into())));
        assert_eq!(
            fork["request"]["systemInstruction"],
            parent["request"]["systemInstruction"]
        );
        assert_eq!(
            fork["request"]["contents"][0]["parts"][0]["text"],
            "question"
        );
        stage.record("/v1internal:streamGenerateContent", &outcome).expect("recorded");

        let records = ledger(&dir);
        assert_eq!(records.len(), 2);
        assert_eq!(records[0]["kind"], LEDGER_KIND);
        assert_eq!(records[0]["baseline_conversation_id"], PARENT);
        assert_eq!(
            records[0]["target"], "/v1internal:streamGenerateContent",
            "no query"
        );
        assert_eq!(records[1]["origin"], LEDGER_ORIGIN);
        assert_eq!(records[1]["rewrote"], json!(["agy_conversation_id"]));
        assert_eq!(
            records[1]["replaced_conversation_id"],
            json!({"from": FORK, "to": PARENT})
        );
        // Nothing of the request's content reaches the ledger.
        let text = serde_json::to_string(&records).expect("serializes");
        assert!(!text.contains("You are agy") && !text.contains("question"));
    }

    #[test]
    fn an_agy_forks_notice_turn_is_dropped_and_only_it() {
        let (dir, stage) = stage(PrefixNormalizationSpec::agy_in_process_fork());
        stage.normalize(&mut agy_request(PARENT, "journal"));
        let mut fork = agy_fork_request();
        let outcome = stage.normalize(&mut fork);
        assert_eq!(
            outcome.rewrote,
            [PrefixRule::AgyConversationId, PrefixRule::AgyForkNotice]
        );
        assert_eq!(outcome.dropped_turns, 1);
        let roles: Vec<&str> = fork["request"]["contents"]
            .as_array()
            .expect("contents")
            .iter()
            .filter_map(|turn| turn["role"].as_str())
            .collect();
        assert_eq!(
            roles,
            ["user", "model", "user"],
            "only the notice turn is gone"
        );
        assert_eq!(
            fork["request"]["contents"][2]["parts"][0]["text"],
            "Event: which tasks are blocked?"
        );
        stage.record("/v1internal:streamGenerateContent", &outcome).expect("recorded");
        assert_eq!(ledger(&dir)[0]["dropped_turns"], 1);
    }

    #[test]
    fn only_the_rules_the_spec_names_apply() {
        let (_dir, notice_only) = stage(PrefixNormalizationSpec {
            rules: vec![PrefixRule::AgyForkNotice],
        });
        notice_only.normalize(&mut agy_request(PARENT, "journal"));
        let mut fork = agy_fork_request();
        let outcome = notice_only.normalize(&mut fork);
        assert_eq!(outcome.rewrote, [PrefixRule::AgyForkNotice]);
        assert!(outcome.remembered_id.is_none());
        let system = fork["request"]["systemInstruction"].to_string();
        assert!(system.contains(FORK), "the fork keeps its own id: {system}");

        let (_dir, id_only) = stage(PrefixNormalizationSpec {
            rules: vec![PrefixRule::AgyConversationId],
        });
        id_only.normalize(&mut agy_request(PARENT, "journal"));
        let mut fork = agy_fork_request();
        let outcome = id_only.normalize(&mut fork);
        assert_eq!(outcome.rewrote, [PrefixRule::AgyConversationId]);
        assert_eq!(
            fork["request"]["contents"].as_array().map(Vec::len),
            Some(4),
            "the notice stays"
        );
    }

    #[test]
    fn a_turn_that_only_quotes_a_fork_notice_is_kept() {
        let (_dir, stage) = stage(PrefixNormalizationSpec::agy_in_process_fork());
        let mut quoting = agy_request(PARENT, "q");
        let contents = quoting["request"]["contents"].as_array_mut().expect("contents");
        // Not a system message: the operator pasting a notice.
        contents.push(json!({"role": "user", "parts": [
            {"text": "Why did agy say <fork_notice>moved</fork_notice>?"}
        ]}));
        // A notice turn with a non-text part.
        let mut with_file = fork_notice_turn();
        with_file["parts"]
            .as_array_mut()
            .expect("parts")
            .push(json!({"inlineData": {"mimeType": "text/plain", "data": ""}}));
        contents.push(with_file);
        // The model quoting one.
        let mut model = fork_notice_turn();
        model["role"] = json!("model");
        contents.push(model);
        // A notice whose element is not closed.
        contents.push(json!({"role": "user", "parts": [
            {"text": "<SYSTEM_MESSAGE><fork_notice>branched</SYSTEM_MESSAGE>"}
        ]}));
        let before = quoting.clone();
        let outcome = stage.normalize(&mut quoting);
        assert!(!outcome.rewrote.contains(&PrefixRule::AgyForkNotice));
        assert_eq!(quoting, before);
    }

    #[test]
    fn an_agy_request_with_another_system_instruction_is_its_own_baseline() {
        let (_dir, stage) = stage(PrefixNormalizationSpec::agy_in_process_fork());
        stage.normalize(&mut agy_request(PARENT, "first"));
        let mut other = agy_request(FORK, "q");
        other["request"]["systemInstruction"]["parts"][0]["text"] = json!("Another workspace.\n");
        let before = other.clone();
        let outcome = stage.normalize(&mut other);
        assert_eq!(outcome.remembered_id.as_deref(), Some(FORK));
        assert!(!outcome.changed());
        assert_eq!(other, before);
        // The baseline's own later requests are never rewritten.
        let mut again = agy_request(PARENT, "second");
        assert!(!stage.normalize(&mut again).changed());
    }

    #[test]
    fn a_bare_gemini_body_is_normalized_and_other_shapes_are_left_alone() {
        let (_dir, stage) = stage(PrefixNormalizationSpec::agy_in_process_fork());
        let bare = |id: &str| agy_request(id, "q")["request"].clone();
        stage.normalize(&mut bare(PARENT));
        let mut fork = bare(FORK);
        assert_eq!(
            stage.normalize(&mut fork).rewrote,
            [PrefixRule::AgyConversationId]
        );
        assert_eq!(fork, bare(PARENT));
        // A chat-shaped body naming a conversation id is not agy's request.
        let mut chat = json!({"messages": [
            {"role": "system", "content": format!("Conversation ID: {FORK}")},
            {"role": "user", "content": "q"}
        ]});
        let before = chat.clone();
        assert_eq!(stage.normalize(&mut chat), Outcome::default());
        assert_eq!(chat, before);
    }

    #[test]
    fn an_outcome_without_a_rewrite_or_a_new_baseline_records_nothing() {
        let (dir, stage) = stage(PrefixNormalizationSpec::agy_in_process_fork());
        stage.record("/x", &Outcome::default()).expect("nothing to record");
        assert!(ledger(&dir).is_empty());
    }

    /// A baseline whose record cannot be written is forgotten, so no later
    /// rewrite names a baseline the ledger never recorded.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_baseline_the_ledger_cannot_record_is_forgotten() {
        let ledger =
            SynthesizedTurnLedger::open(std::path::Path::new("/dev/full")).expect("ledger");
        let stage = PrefixNormalizer::new(
            PrefixNormalizationSpec::agy_in_process_fork(),
            Arc::new(ledger),
        )
        .expect("stage");
        let mut parent = agy_request(PARENT, "first");
        let outcome = stage.normalize(&mut parent);
        assert!(stage.record("/x", &outcome).is_err());
        // The next conversation with the same instruction is the baseline now.
        let mut fork = agy_request(FORK, "q");
        let outcome = stage.normalize(&mut fork);
        assert_eq!(outcome.remembered_id.as_deref(), Some(FORK));
        assert!(!outcome.changed());
    }

    #[test]
    fn the_baseline_memory_is_bounded() {
        let (_dir, stage) = stage(PrefixNormalizationSpec::agy_in_process_fork());
        for n in 0..MAX_AGY_BASELINES {
            let mut request = agy_request(PARENT, "q");
            request["request"]["systemInstruction"]["parts"][0]["text"] =
                json!(format!("ws {n}\n"));
            assert!(stage.normalize(&mut request).remembered_id.is_some());
        }
        let mut past = agy_request(PARENT, "q");
        past["request"]["systemInstruction"]["parts"][0]["text"] = json!("one more\n");
        assert_eq!(stage.normalize(&mut past), Outcome::default());
        let mut fork = past.clone();
        fork["request"]["systemInstruction"]["parts"][1]["text"] =
            json!(format!("Conversation ID: {FORK}\n"));
        assert!(
            !stage.normalize(&mut fork).changed(),
            "an unremembered instruction is not rewritten"
        );
    }
}
