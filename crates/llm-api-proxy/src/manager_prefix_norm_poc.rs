// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! TEST-ONLY measurement stage for Manager technique G: proxy prefix
//! normalization.
//!
//! This module exists only with the `manager-feed-poc` Cargo feature, which no
//! shipped binary enables. It is the measurement prototype the operator asked
//! for on 2026-11-14 (milestone M12), not the production stage. The design under
//! evaluation is `specs/Manager-Agent.md` § "G. Proxy prefix normalization" and
//! `specs/Active-Proxy.md` § "Prefix normalization (Manager technique G)".
//!
//! A forked or resumed agent session can diverge from its baseline early in its
//! requests, in details that carry no meaning for the Manager's question. The
//! provider's prompt cache is keyed by the exact prefix, so one such detail
//! makes the fork write everything after it again. This stage rewrites the
//! listed details back to the baseline's values before the request is
//! forwarded. Two rules are implemented, each recognized by its shape:
//!
//! 1. **agy's conversation identity** ([`AGY_CONVERSATION_ID`]). An agy
//!    (Antigravity) conversation's system instruction ends with
//!    `Conversation ID: <uuid>` and an artifact directory naming the same id.
//!    A `ForkConversation` fork carries its own id there. The stage remembers
//!    the first id it saw for each system instruction (with the id masked) and
//!    replaces a later conversation's id, in the system instruction only, with
//!    that baseline id.
//! 2. **Claude Code's first-request environment message**
//!    ([`CLAUDE_FIRST_REQUEST_SYSTEM`]). Claude Code 2.1.322 ends a session's
//!    first request with a `system`-role `# Environment` message whose content
//!    is a list of text blocks. Its later requests, resumes and forks carry the
//!    same text at the same position, but as a plain string, so their bytes
//!    differ from the first request's there. The stage remembers the message,
//!    with the conversation items before it, and gives every later request
//!    whose items start with those items the first request's form back (or
//!    inserts it, should a request drop it).
//!    The inserted copies carry no `cache_control`, so the request's own
//!    breakpoints are unchanged; the provider reaches the entry the first
//!    request wrote there through its lookback.
//! 3. **Codex's input item ids.** Codex 0.167.1 sends every Responses `input`
//!    message with an `id`. A resumed thread replays the ids it stored, but each
//!    `codex exec fork` process gives the first developer message (its
//!    permissions and instructions) a new id, while its text is the same
//!    (measured against the scenario mock, 2026-11-14). That id is the first
//!    conversation item, so no two forks share a prefix past the instructions
//!    and tools. The stage remembers the first id it saw for each message,
//!    keyed by the request's `prompt_cache_key` (a fork keeps its parent's),
//!    role and content, and gives a later message with the same key that id
//!    back.
//! 4. **agy's fork notice** ([`AGY_FORK_NOTICE`]). agy (1.4.7) gives a
//!    `ForkConversation` fork one more user turn than its parent, right before
//!    the fork's own question: a `<SYSTEM_MESSAGE>` holding a `<fork_notice>`
//!    that the conversation was branched and its artifact directory moved
//!    (about 300 tokens; measured 2026-11-15, specs/Manager-Agent.md § Results
//!    (2026-11-15)). Continuing forward and rewinding never send it, so it
//!    is what a fork reads uncached on every event beyond them. A Manager fork
//!    answers one question and makes no artifacts, so the stage drops the
//!    turn, which needs no memory of a baseline.
//!
//! A request is matched to its baseline by content, never by session identity:
//! an in-process fork shares its parent's credentials, and a process fork has a
//! session id of its own.
//!
//! It is enabled by environment variables, read once:
//!
//! - `AH_TEST_MANAGER_NORMALIZE=1`: turns the stage on.
//! - `AH_TEST_MANAGER_NORMALIZE_LEDGER`: a JSONL file that gets one record per
//!   request the stage looked at: what it recorded as a baseline and what it
//!   rewrote. Records hold rule names, ids and sizes, never header values, so no
//!   credential reaches the ledger.
//! - `AH_TEST_MANAGER_NORMALIZE_STATE`: a JSON file holding the rules' memory of
//!   baselines, read at start and rewritten whenever a baseline is recorded. The
//!   measurement starts one proxy process per agent process, so this file stands
//!   in for the one long-lived proxy instance that sees a baseline and all its
//!   forks.

use std::collections::HashMap;
use std::io::Write as _;
use std::sync::{Mutex, OnceLock};

use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// The rule name of agy's conversation-identity rewrite.
pub const AGY_CONVERSATION_ID: &str = "agy_conversation_id";

/// The rule name of Claude Code's first-request environment re-insertion.
pub const CLAUDE_FIRST_REQUEST_SYSTEM: &str = "claude_first_request_system";

/// The rule name of Codex's input item id rewrite.
pub const CODEX_ITEM_ID: &str = "codex_item_id";

/// The rule name of agy's fork-notice removal.
pub const AGY_FORK_NOTICE: &str = "agy_fork_notice";

/// What the stage did to one request.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Outcome {
    /// Rules that recorded this request as a baseline.
    pub recorded: Vec<&'static str>,
    /// Rules that rewrote this request.
    pub rewrote: Vec<&'static str>,
    /// For the agy rule: the id replaced and its replacement.
    pub replaced_id: Option<(String, String)>,
}

impl Outcome {
    /// Whether the request body changed.
    pub fn changed(&self) -> bool {
        !self.rewrote.is_empty()
    }
}

/// One remembered Claude Code first request.
#[derive(Debug, Serialize, Deserialize)]
struct ClaudeFirst {
    /// The conversation items before the trailing system messages, without
    /// `cache_control`, serialized: the prefix a later request must start with.
    before: Vec<String>,
    /// The trailing system messages, without `cache_control`.
    system: Vec<Value>,
}

/// The state the rules keep between requests.
#[derive(Debug, Default, Serialize, Deserialize)]
pub struct Normalizer {
    /// agy: the baseline id per system instruction with its id masked.
    agy_baselines: HashMap<String, String>,
    /// Claude Code: every first request seen.
    claude_firsts: Vec<ClaudeFirst>,
    /// Codex: the first id seen per `prompt_cache_key`, role and content.
    #[serde(default)]
    codex_item_ids: HashMap<String, String>,
}

/// The process-wide stage, with its ledger.
#[derive(Debug)]
pub struct NormalizeStage {
    state: Mutex<Normalizer>,
    ledger: Option<Mutex<std::fs::File>>,
    state_path: Option<std::path::PathBuf>,
}

/// The stage of this process, or `None` when it is off.
pub fn stage() -> Option<&'static NormalizeStage> {
    static STAGE: OnceLock<Option<NormalizeStage>> = OnceLock::new();
    STAGE.get_or_init(NormalizeStage::from_env).as_ref()
}

impl NormalizeStage {
    fn from_env() -> Option<Self> {
        if !std::env::var("AH_TEST_MANAGER_NORMALIZE").is_ok_and(|v| v == "1") {
            return None;
        }
        let ledger = std::env::var_os("AH_TEST_MANAGER_NORMALIZE_LEDGER").and_then(|path| {
            std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&path)
                .map_err(|error| {
                    tracing::warn!(?path, %error, "manager normalize PoC: cannot open the ledger")
                })
                .ok()
                .map(Mutex::new)
        });
        let state_path =
            std::env::var_os("AH_TEST_MANAGER_NORMALIZE_STATE").map(std::path::PathBuf::from);
        let state = state_path
            .as_ref()
            .and_then(|path| std::fs::read(path).ok())
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        Some(Self {
            state: Mutex::new(state),
            ledger,
            state_path,
        })
    }

    /// Normalize `payload` in place and record what happened for `target`.
    pub fn normalize(&self, target: &str, payload: &mut Value) -> Outcome {
        let outcome = match self.state.lock() {
            Ok(mut state) => {
                let outcome = state.normalize(payload);
                if !outcome.recorded.is_empty() {
                    self.save(&state);
                }
                outcome
            }
            Err(_) => return Outcome::default(),
        };
        if let Some(ledger) = &self.ledger {
            let record = json!({
                "at_ms": std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0, |d| d.as_millis() as u64),
                "target": target.split('?').next().unwrap_or(target),
                "recorded": outcome.recorded,
                "rewrote": outcome.rewrote,
                "replaced_id": outcome.replaced_id.as_ref().map(|(from, to)| json!({"from": from, "to": to})),
            });
            if let Ok(mut file) = ledger.lock() {
                let _ = writeln!(file, "{record}");
            }
        }
        outcome
    }
}

impl NormalizeStage {
    /// Write the rules' memory to the state file, through a temporary file so a
    /// concurrent reader never sees half of it.
    fn save(&self, state: &Normalizer) {
        let Some(path) = &self.state_path else {
            return;
        };
        let temporary = path.with_extension("tmp");
        let written = serde_json::to_vec(state)
            .map_err(std::io::Error::other)
            .and_then(|bytes| std::fs::write(&temporary, bytes))
            .and_then(|()| std::fs::rename(&temporary, path));
        if let Err(error) = written {
            tracing::warn!(?path, %error, "manager normalize PoC: cannot save the state");
        }
    }
}

impl Normalizer {
    /// Apply every rule to `payload`, in place.
    pub fn normalize(&mut self, payload: &mut Value) -> Outcome {
        let mut outcome = Outcome::default();
        self.agy_conversation_id(payload, &mut outcome);
        self.claude_first_request_system(payload, &mut outcome);
        self.codex_item_id(payload, &mut outcome);
        agy_fork_notice(payload, &mut outcome);
        outcome
    }

    /// Rule 3: Codex's per-process id of an `input` message (module docs).
    /// Only messages are touched: a reasoning or tool-call item's id names the
    /// provider's own output, which a later request must refer to unchanged.
    fn codex_item_id(&mut self, payload: &mut Value, outcome: &mut Outcome) {
        let Some(cache_key) = payload.get("prompt_cache_key").and_then(Value::as_str) else {
            return;
        };
        let cache_key = cache_key.to_string();
        let Some(items) = payload.get_mut("input").and_then(Value::as_array_mut) else {
            return;
        };
        let (mut recorded, mut rewrote) = (false, false);
        for item in items.iter_mut() {
            if item.get("type").and_then(Value::as_str) != Some("message") {
                continue;
            }
            let Some(id) = item.get("id").and_then(Value::as_str).map(str::to_string) else {
                continue;
            };
            let key = format!(
                "{cache_key}\u{0}{}\u{0}{}",
                role(item).unwrap_or(""),
                item.get("content").map(Value::to_string).unwrap_or_default()
            );
            let first = self.codex_item_ids.entry(key).or_insert_with(|| {
                recorded = true;
                id.clone()
            });
            if *first != id {
                item["id"] = Value::String(first.clone());
                rewrote = true;
                if outcome.replaced_id.is_none() {
                    outcome.replaced_id = Some((id, first.clone()));
                }
            }
        }
        if recorded {
            outcome.recorded.push(CODEX_ITEM_ID);
        }
        if rewrote {
            outcome.rewrote.push(CODEX_ITEM_ID);
        }
    }

    /// Rule 1: agy's `Conversation ID: <uuid>` in the system instruction.
    fn agy_conversation_id(&mut self, payload: &mut Value, outcome: &mut Outcome) {
        static ID: OnceLock<Regex> = OnceLock::new();
        let id_re = ID.get_or_init(|| {
            Regex::new(r"Conversation ID: ([0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12})")
                .expect("static regex")
        });
        let Some(mut texts) = system_instruction_texts(payload) else {
            return;
        };
        let joined: String = texts.iter().map(|text| text.as_str().unwrap_or("")).collect();
        let Some(id) = id_re.captures(&joined).map(|c| c[1].to_string()) else {
            return;
        };
        let key = joined.replace(&id, "<conversation-id>");
        let baseline = self.agy_baselines.entry(key).or_insert_with(|| id.clone()).clone();
        if baseline == id {
            outcome.recorded.push(AGY_CONVERSATION_ID);
            return;
        }
        for text in texts.iter_mut() {
            if let Some(value) = text.as_str() {
                if value.contains(&id) {
                    let replaced = value.replace(&id, &baseline);
                    **text = Value::String(replaced);
                }
            }
        }
        outcome.rewrote.push(AGY_CONVERSATION_ID);
        outcome.replaced_id = Some((id, baseline));
    }

    /// Rule 2: Claude Code's `system`-role environment message of a first request.
    ///
    /// A request that continues a remembered first request gets that request's
    /// form of the message back. Only a request that continues none and ends
    /// in `system`-role messages is remembered as a first request: a resumed
    /// request may end in `system`-role messages of its own (Claude Code
    /// 2.1.322 appends one announcing the tools that became available).
    fn claude_first_request_system(&mut self, payload: &mut Value, outcome: &mut Outcome) {
        let Some(messages) = payload.get_mut("messages").and_then(Value::as_array_mut) else {
            return;
        };
        // The longest remembered first request this one continues.
        let continued = self
            .claude_firsts
            .iter()
            .filter(|first| {
                first.before.len() < messages.len()
                    && first
                        .before
                        .iter()
                        .zip(messages.iter())
                        .all(|(remembered, message)| *remembered == comparable(message))
            })
            .max_by_key(|first| first.before.len());
        if let Some(first) = continued {
            if restore_system_messages(messages, first) {
                outcome.rewrote.push(CLAUDE_FIRST_REQUEST_SYSTEM);
            }
            return;
        }
        let trailing = messages
            .iter()
            .rev()
            .take_while(|message| role(message) == Some("system"))
            .count();
        let split = messages.len() - trailing;
        if trailing == 0 || split == 0 {
            return;
        }
        let before = messages[..split].iter().map(comparable).collect();
        let system = messages[split..].iter().map(without_cache_control).collect();
        self.claude_firsts.push(ClaudeFirst { before, system });
        outcome.recorded.push(CLAUDE_FIRST_REQUEST_SYSTEM);
    }
}

/// Give `messages`, which continue `first`, the first request's form of its
/// `system`-role messages at the same position; returns whether anything
/// changed.
fn restore_system_messages(messages: &mut Vec<Value>, first: &ClaudeFirst) -> bool {
    let at = first.before.len();
    let mut changed = false;
    for (offset, system) in first.system.iter().enumerate() {
        let position = at + offset;
        match messages.get(position) {
            // Claude Code 2.1.322 keeps the message on resume and fork but
            // re-encodes it: a plain string where the first request sent a
            // list of text blocks. Same text, other bytes: the first
            // request's form is put back.
            Some(message) if role(message) == Some("system") => {
                if message_text(message) != message_text(system) {
                    // Not the baseline's message: leave the rest alone.
                    break;
                }
                if comparable(message) != comparable(system) {
                    messages[position] = system.clone();
                    changed = true;
                }
            }
            // A request that dropped the message gets it back in place.
            _ => {
                messages.insert(position, system.clone());
                changed = true;
            }
        }
    }
    changed
}

/// The text values of a Gemini system instruction, in the Cloud Code envelope
/// (`request.systemInstruction`) or the bare Gemini body (`systemInstruction`),
/// or of a leading `system` message when the request is in the chat shape (the
/// scenario mock serves agy's requests translated to chat completions).
fn system_instruction_texts(payload: &mut Value) -> Option<Vec<&mut Value>> {
    if payload.pointer("/messages/0/role").and_then(Value::as_str) == Some("system") {
        let content = payload.pointer_mut("/messages/0/content")?;
        return Some(match content {
            Value::Array(blocks) => blocks.iter_mut().filter_map(|b| b.get_mut("text")).collect(),
            text => vec![text],
        });
    }
    let instruction = if payload.pointer("/request/systemInstruction").is_some() {
        payload.pointer_mut("/request/systemInstruction")?
    } else {
        payload.get_mut("systemInstruction")?
    };
    let parts = instruction.get_mut("parts")?.as_array_mut()?;
    Some(parts.iter_mut().filter_map(|part| part.get_mut("text")).collect())
}

/// Rule 4: drop agy's `<fork_notice>` user turn (module docs). A turn is the
/// notice when it is a `user` turn whose every part is text and whose text
/// holds a whole `<fork_notice>` element inside a `<SYSTEM_MESSAGE>`; a turn
/// with anything else in it (the operator quoting a notice, a tool result)
/// is kept.
fn agy_fork_notice(payload: &mut Value, outcome: &mut Outcome) {
    let contents = if payload.pointer("/request/contents").is_some() {
        payload.pointer_mut("/request/contents")
    } else {
        payload.get_mut("contents")
    };
    let Some(contents) = contents.and_then(Value::as_array_mut) else {
        return;
    };
    let is_notice = |turn: &Value| {
        if turn.get("role").and_then(Value::as_str) != Some("user") {
            return false;
        }
        let Some(parts) = turn.get("parts").and_then(Value::as_array).filter(|p| !p.is_empty())
        else {
            return false;
        };
        let mut text = String::new();
        for part in parts {
            let only_text = part.as_object().is_some_and(|part| {
                part.keys().all(|key| key == "text" || key == "thoughtSignature")
            });
            match part.get("text").and_then(Value::as_str) {
                Some(value) if only_text => text.push_str(value),
                _ => return false,
            }
        }
        let notice = text
            .find("<fork_notice>")
            .is_some_and(|start| text[start..].contains("</fork_notice>"));
        notice && text.contains("<SYSTEM_MESSAGE>")
    };
    let before = contents.len();
    contents.retain(|turn| !is_notice(turn));
    if contents.len() != before {
        outcome.rewrote.push(AGY_FORK_NOTICE);
    }
}

/// A message's text, whether its content is a string or a list of text blocks.
fn message_text(message: &Value) -> String {
    match message.get("content") {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Array(blocks)) => blocks
            .iter()
            .filter_map(|block| block.get("text").and_then(Value::as_str))
            .collect(),
        _ => String::new(),
    }
}

fn role(message: &Value) -> Option<&str> {
    message.get("role").and_then(Value::as_str)
}

/// `value` without any `cache_control` key, at any depth.
fn without_cache_control(value: &Value) -> Value {
    match value {
        Value::Object(map) => Value::Object(
            map.iter()
                .filter(|(key, _)| key.as_str() != "cache_control")
                .map(|(key, value)| (key.clone(), without_cache_control(value)))
                .collect(),
        ),
        Value::Array(items) => Value::Array(items.iter().map(without_cache_control).collect()),
        other => other.clone(),
    }
}

/// A conversation item as compared between requests: its content without
/// breakpoints, which move from request to request.
fn comparable(message: &Value) -> String {
    without_cache_control(message).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    const PARENT: &str = "11111111-2222-3333-4444-555555555555";
    const FORK: &str = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";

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

    #[test]
    fn an_agy_fork_gets_its_baselines_conversation_id_back() {
        let mut normalizer = Normalizer::default();
        let mut parent = agy_request(PARENT, "first");
        let parent_before = parent.clone();
        assert_eq!(
            normalizer.normalize(&mut parent).recorded,
            [AGY_CONVERSATION_ID]
        );
        assert_eq!(parent, parent_before, "the baseline is forwarded unchanged");

        let mut fork = agy_request(FORK, "question");
        let outcome = normalizer.normalize(&mut fork);
        assert_eq!(outcome.rewrote, [AGY_CONVERSATION_ID]);
        assert_eq!(
            outcome.replaced_id,
            Some((FORK.to_string(), PARENT.to_string()))
        );
        assert_eq!(
            fork["request"]["systemInstruction"],
            parent["request"]["systemInstruction"]
        );
        assert_eq!(
            fork["request"]["contents"][0]["parts"][0]["text"],
            "question"
        );
    }

    /// agy's fork notice as agy 1.4.7 sends it (the directories shortened).
    fn agy_fork_notice_turn() -> Value {
        json!({"role": "user", "parts": [{"text": format!(
            "The following is a <SYSTEM_MESSAGE> not actually sent by the user. It is provided \
             by the system as important information to pay attention to.\n\n<SYSTEM_MESSAGE>\n\
             <fork_notice>\nThis conversation was branched from a previous conversation \
             (ID: {PARENT}).\n\nYour active artifact directory has changed:\n- Old artifact \
             directory (referenced in past steps): /h/brain/{PARENT}\n- New artifact directory \
             (use for all new work): /h/brain/{FORK}\n</fork_notice>\n</SYSTEM_MESSAGE>"
        )}]})
    }

    #[test]
    fn an_agy_forks_notice_turn_is_dropped() {
        let mut normalizer = Normalizer::default();
        normalizer.normalize(&mut agy_request(PARENT, "journal"));
        let mut fork = agy_request(FORK, "journal");
        let contents = fork["request"]["contents"].as_array_mut().expect("contents");
        contents.push(json!({"role": "model", "parts": [{"text": "Noted."}]}));
        contents.push(agy_fork_notice_turn());
        contents
            .push(json!({"role": "user", "parts": [{"text": "Event: which tasks are blocked?"}]}));
        let outcome = normalizer.normalize(&mut fork);
        assert_eq!(outcome.rewrote, [AGY_CONVERSATION_ID, AGY_FORK_NOTICE]);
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
    }

    #[test]
    fn a_turn_that_only_quotes_a_fork_notice_is_kept() {
        let mut normalizer = Normalizer::default();
        let mut quoting = agy_request(PARENT, "q");
        let contents = quoting["request"]["contents"].as_array_mut().expect("contents");
        // Not a system message: the operator pasting a notice.
        contents.push(json!({"role": "user", "parts": [
            {"text": "Why did agy say <fork_notice>moved</fork_notice>?"}
        ]}));
        // A notice turn with a non-text part.
        let mut with_file = agy_fork_notice_turn();
        with_file["parts"]
            .as_array_mut()
            .expect("parts")
            .push(json!({"inlineData": {"mimeType": "text/plain", "data": ""}}));
        contents.push(with_file);
        // The model quoting one.
        let mut model = agy_fork_notice_turn();
        model["role"] = json!("model");
        contents.push(model);
        let before = quoting.clone();
        let outcome = normalizer.normalize(&mut quoting);
        assert!(!outcome.rewrote.contains(&AGY_FORK_NOTICE));
        assert_eq!(quoting, before);
    }

    #[test]
    fn an_agy_request_in_the_chat_shape_is_normalized_too() {
        let chat = |id: &str| {
            json!({"messages": [
                {"role": "system", "content": format!("You are agy.\nConversation ID: {id}\n")},
                {"role": "user", "content": "q"}
            ]})
        };
        let mut normalizer = Normalizer::default();
        normalizer.normalize(&mut chat(PARENT));
        let mut fork = chat(FORK);
        assert_eq!(
            normalizer.normalize(&mut fork).rewrote,
            [AGY_CONVERSATION_ID]
        );
        assert_eq!(fork, chat(PARENT));
    }

    #[test]
    fn an_agy_request_with_another_system_instruction_is_its_own_baseline() {
        let mut normalizer = Normalizer::default();
        normalizer.normalize(&mut agy_request(PARENT, "first"));
        let mut other = agy_request(FORK, "q");
        other["request"]["systemInstruction"]["parts"][0]["text"] = json!("Another workspace.\n");
        let outcome = normalizer.normalize(&mut other);
        assert_eq!(outcome.recorded, [AGY_CONVERSATION_ID]);
        assert!(!outcome.changed());
    }

    fn user(text: &str, breakpoint: bool) -> Value {
        let mut block = json!({"type": "text", "text": text});
        if breakpoint {
            block["cache_control"] = json!({"type": "ephemeral", "ttl": "1h"});
        }
        json!({"role": "user", "content": [block]})
    }

    fn assistant(text: &str) -> Value {
        json!({"role": "assistant", "content": [{"type": "text", "text": text}]})
    }

    fn environment() -> Value {
        json!({"role": "system", "content": [
            {"type": "text", "text": "# Environment\nToday's date: 2026-11-14", "cache_control": {"type": "ephemeral"}}
        ]})
    }

    #[test]
    fn a_claude_resume_gets_the_first_requests_environment_back_in_place() {
        let mut normalizer = Normalizer::default();
        let mut first = json!({"messages": [user("seed", false), environment()]});
        assert_eq!(
            normalizer.normalize(&mut first).recorded,
            [CLAUDE_FIRST_REQUEST_SYSTEM]
        );

        let mut fork =
            json!({"messages": [user("seed", false), assistant("Noted."), user("question", true)]});
        assert_eq!(
            normalizer.normalize(&mut fork).rewrote,
            [CLAUDE_FIRST_REQUEST_SYSTEM]
        );
        let messages = fork["messages"].as_array().unwrap();
        assert_eq!(messages.len(), 4);
        assert_eq!(messages[1], without_cache_control(&environment()));
        assert_eq!(messages[2], assistant("Noted."));
        assert!(
            messages[3]["content"][0].get("cache_control").is_some(),
            "breakpoints kept"
        );
    }

    #[test]
    fn a_claude_resume_that_re_encodes_the_environment_as_a_string_gets_the_blocks_back() {
        let mut normalizer = Normalizer::default();
        normalizer.normalize(&mut json!({"messages": [user("seed", false), environment()]}));
        let as_string =
            json!({"role": "system", "content": "# Environment\nToday's date: 2026-11-14"});
        let mut fork = json!({"messages": [
            user("seed", false), as_string, assistant("Noted."), user("question", true)
        ]});
        assert_eq!(
            normalizer.normalize(&mut fork).rewrote,
            [CLAUDE_FIRST_REQUEST_SYSTEM]
        );
        let messages = fork["messages"].as_array().unwrap();
        assert_eq!(messages.len(), 4);
        assert_eq!(messages[1], without_cache_control(&environment()));
        // Already in the first request's form: nothing to do.
        let mut again = fork.clone();
        assert!(!normalizer.normalize(&mut again).changed());
        // Another system text at that position is not the baseline's.
        let mut other = json!({"messages": [
            user("seed", false), {"role": "system", "content": "other"}, user("q", true)
        ]});
        assert!(!normalizer.normalize(&mut other).changed());
    }

    #[test]
    fn a_claude_resume_ending_in_its_own_system_message_is_restored_not_recorded() {
        let mut normalizer = Normalizer::default();
        normalizer.normalize(&mut json!({"messages": [user("seed", false), environment()]}));
        let as_string =
            json!({"role": "system", "content": "# Environment\nToday's date: 2026-11-14"});
        let tools = json!({"role": "system", "content": [{"type": "text", "text": "Tools became available."}]});
        let mut fork = json!({"messages": [
            user("seed", false), as_string, assistant("Noted."), user("question", false), tools
        ]});
        let outcome = normalizer.normalize(&mut fork);
        assert_eq!(outcome.rewrote, [CLAUDE_FIRST_REQUEST_SYSTEM]);
        assert!(outcome.recorded.is_empty());
        assert_eq!(fork["messages"][1], without_cache_control(&environment()));
        assert_eq!(fork["messages"][4], tools);
    }

    #[test]
    fn a_codex_fork_gets_its_baselines_message_ids_back() {
        let developer = |id: &str| {
            json!({"type": "message", "role": "developer", "id": id,
                   "content": [{"type": "input_text", "text": "<permissions>"}]})
        };
        let user = |id: &str, text: &str| {
            json!({"type": "message", "role": "user", "id": id,
                   "content": [{"type": "input_text", "text": text}]})
        };
        let mut normalizer = Normalizer::default();
        let mut baseline = json!({"prompt_cache_key": "thread-1",
            "input": [developer("msg_a"), user("msg_u1", "entry 1")]});
        let outcome = normalizer.normalize(&mut baseline);
        assert_eq!(outcome.recorded, [CODEX_ITEM_ID]);
        assert!(!outcome.changed());
        let reasoning = json!({"type": "reasoning", "id": "rs_1", "summary": []});
        let mut fork = json!({"prompt_cache_key": "thread-1",
            "input": [developer("msg_b"), user("msg_u1", "entry 1"), reasoning.clone(),
                      user("msg_q", "question")]});
        let outcome = normalizer.normalize(&mut fork);
        assert_eq!(outcome.rewrote, [CODEX_ITEM_ID]);
        assert_eq!(outcome.replaced_id, Some(("msg_b".into(), "msg_a".into())));
        assert_eq!(fork["input"][0]["id"], "msg_a");
        assert_eq!(
            fork["input"][2], reasoning,
            "a non-message item is untouched"
        );
        assert_eq!(
            fork["input"][3]["id"], "msg_q",
            "a new message keeps its id"
        );
        // Another thread's key is its own baseline.
        let mut other = json!({"prompt_cache_key": "thread-2", "input": [developer("msg_c")]});
        assert!(!normalizer.normalize(&mut other).changed());
        assert_eq!(other["input"][0]["id"], "msg_c");
    }

    #[test]
    fn a_claude_request_that_does_not_continue_a_first_request_is_left_alone() {
        let mut normalizer = Normalizer::default();
        normalizer.normalize(&mut json!({"messages": [user("seed", false), environment()]}));
        let mut other =
            json!({"messages": [user("other seed", false), assistant("x"), user("q", true)]});
        let before = other.clone();
        assert!(!normalizer.normalize(&mut other).changed());
        assert_eq!(other, before);
        // A first request repeated (a retry) is not recorded twice, nor rewritten.
        let mut retry = json!({"messages": [user("seed", true), environment()]});
        assert_eq!(normalizer.normalize(&mut retry), Outcome::default());
    }
}
