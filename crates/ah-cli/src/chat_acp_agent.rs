// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah acp agent chat`: the WebUI chat providers of `ah ask` as an ACP agent
//! (CLD-AREQ20; `specs/3rd-Party-Agents/Claude-Code-Web.md` § "Design: WebUI
//! chat providers as ACP agents (CLD-M14)").
//!
//! One ACP session is one provider conversation. Each `session/prompt` is
//! one `ah ask` turn through the Electron automation host
//! ([`crate::cloud_coding::submit_chat_turn`], the same spawn, ready,
//! `submitResearchBrief` and shutdown `ah ask` runs), continuing the
//! conversation the previous turn created by its id; the host's streamed
//! events become `session/update`s ([`ah_provider_acp::chat`]). A chat
//! provider asks for no tool approvals, so there are no permission requests.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use agent_client_protocol::{SessionInfoUpdate, SessionUpdate};
use ah_config_types::ask::ThinkingLevel;
use ah_provider_acp::chat::{ChatEnd, ChatMapper};
use ah_provider_acp::{
    AgentDescription, CreatedSession, ErrorKind, NewSessionInput, ProviderBackend, ProviderError,
    Turn, TurnEnd, harbor_meta,
};
use clap::Args;
use serde_json::{Value, json};

use crate::cloud_coding::{
    ChatContinuation, ChatService, is_authentication_error, submit_chat_turn,
};

/// The default limit of one turn, in seconds (a long reasoning answer can
/// take many minutes; the client cancels sooner when it wants to).
pub const DEFAULT_TURN_TIMEOUT_SECS: u64 = 1_200;

/// `ah acp agent chat`.
#[derive(Args, Clone, Debug)]
pub struct ChatArgs {
    /// The chat service: chatgpt, claude, gemini or grok
    #[arg(long, value_enum)]
    pub service: ChatService,
    /// The Agent Browser Profile to use (default: the best profile signed
    /// in to the service, as `ah ask` chooses)
    #[arg(long, value_name = "NAME")]
    pub browser_profile: Option<String>,
    /// The reasoning level of a session whose `session/new` names none
    /// (instant, think, xthink, deep-think)
    #[arg(long, value_name = "LEVEL")]
    pub thinking: Option<String>,
    /// Use temporary (no-memory, no-history) chats unless a session says
    /// otherwise
    #[arg(long)]
    pub incognito: bool,
    /// The limit of one turn, in seconds
    #[arg(long, value_name = "SECS", default_value_t = DEFAULT_TURN_TIMEOUT_SECS,
          value_parser = clap::value_parser!(u64).range(1..))]
    pub turn_timeout: u64,
    /// A file whose text goes in front of the first message of each
    /// conversation the adapter starts
    #[arg(long, value_name = "PATH")]
    pub preamble_file: Option<PathBuf>,
}

/// One ACP session: one provider conversation.
struct ChatSession {
    profile: PathBuf,
    thinking: ThinkingLevel,
    incognito: bool,
    /// The provider's conversation id, once a turn created it (or
    /// `session/new` named one to continue).
    conversation_id: Option<String>,
}

struct Chat {
    args: ChatArgs,
    preamble: Option<String>,
    sessions: RefCell<HashMap<String, Rc<tokio::sync::Mutex<ChatSession>>>>,
    /// The automation host's process group of each running turn, so
    /// `session/cancel` can end it.
    hosts: Arc<Mutex<HashMap<String, u32>>>,
    display: RefCell<Option<Arc<crate::display_session::DisplaySession>>>,
}

use std::rc::Rc;

fn thinking_of(value: &str) -> Result<ThinkingLevel, ProviderError> {
    serde_json::from_value(json!(value)).map_err(|_| {
        ProviderError::invalid(
            "invalid_thinking_level",
            format!("{value:?} is not a reasoning level (instant, think, xthink, deep-think)"),
        )
    })
}

fn service_name(service: ChatService) -> &'static str {
    match service {
        ChatService::ChatGpt => "chatgpt",
        ChatService::Claude => "claude",
        ChatService::Gemini => "gemini",
        ChatService::Grok => "grok",
    }
}

/// Runs the adapter on stdin/stdout until the client closes its end.
pub async fn run(args: ChatArgs) -> anyhow::Result<()> {
    let preamble = crate::cloud::acp_agent::read_preamble(args.preamble_file.as_deref())?;
    let backend = Chat {
        preamble,
        args,
        sessions: RefCell::new(HashMap::new()),
        hosts: Arc::new(Mutex::new(HashMap::new())),
        display: RefCell::new(None),
    };
    ah_provider_acp::serve_stdio(backend).await.map_err(|e| anyhow::anyhow!(e))
}

impl Chat {
    /// The profile `ah ask` would use for the service.
    fn profile(&self) -> Result<PathBuf, ProviderError> {
        crate::provider_discovery::discover_chat_services(self.args.browser_profile.as_deref())
            .into_iter()
            .find(|(service, _)| *service == self.args.service)
            .map(|(_, profile)| profile.path)
            .ok_or_else(|| {
                ProviderError::invalid(
                    "no_profile",
                    format!(
                        "no Agent Browser Profile offers {}{}",
                        service_name(self.args.service),
                        self.args
                            .browser_profile
                            .as_deref()
                            .map(|p| format!(" (looked in {p})"))
                            .unwrap_or_default()
                    ),
                )
            })
    }

    /// The display session the automation host draws on (a nested
    /// compositor on headless Linux), made once per process.
    fn display(&self) -> Result<Arc<crate::display_session::DisplaySession>, ProviderError> {
        if let Some(display) = self.display.borrow().as_ref() {
            return Ok(display.clone());
        }
        let display = Arc::new(
            crate::display_session::DisplaySession::ensure().map_err(|e| {
                ProviderError::provider("display_unavailable", format!("no display session: {e}"))
            })?,
        );
        *self.display.borrow_mut() = Some(display.clone());
        Ok(display)
    }

    fn kill_host(&self, session_id: &str) {
        let pid = self.hosts.lock().ok().and_then(|mut h| h.remove(session_id));
        #[cfg(unix)]
        if let Some(pgid) = pid.and_then(|p| libc::pid_t::try_from(p).ok()) {
            // SAFETY: plain syscall; a negative pid targets the process
            // group the automation host leads (`ElectronRpcClient::spawn`).
            unsafe {
                libc::kill(-pgid, libc::SIGKILL);
            }
        }
        #[cfg(not(unix))]
        let _ = pid;
    }
}

#[async_trait::async_trait(?Send)]
impl ProviderBackend for Chat {
    fn describe(&self) -> AgentDescription {
        AgentDescription {
            provider: format!("chat:{}", service_name(self.args.service)),
            // A conversation is continued by naming it in `session/new`
            // (`_meta["agent.harbor"].chat.conversationId`); its history is
            // not replayed, so `session/load` is not offered.
            load_session: false,
        }
    }

    async fn new_session(
        &self,
        input: NewSessionInput,
        _turn: &Turn,
    ) -> Result<CreatedSession, ProviderError> {
        let params = input
            .meta
            .as_ref()
            .and_then(|m| m.get(ah_provider_acp::HARBOR_META_KEY))
            .and_then(|h| h.get("chat"))
            .cloned()
            .unwrap_or(Value::Null);
        let text = |key: &str| {
            params.get(key).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty())
        };
        let thinking = match text("thinkingLevel").or(self.args.thinking.as_deref()) {
            Some(level) => thinking_of(level)?,
            None => ThinkingLevel::default(),
        };
        let incognito =
            params.get("incognito").and_then(Value::as_bool).unwrap_or(self.args.incognito);
        let conversation_id = text("conversationId").map(str::to_owned);
        let profile = self.profile()?;
        let id = input
            .offered_id
            .filter(|id| !id.is_empty() && !self.sessions.borrow().contains_key(id))
            .unwrap_or_else(|| format!("chat-{}", uuid::Uuid::new_v4()));
        let meta = harbor_meta(
            "chat",
            json!({"service": service_name(self.args.service), "profile": profile,
                   "conversationId": conversation_id}),
        );
        self.sessions.borrow_mut().insert(
            id.clone(),
            Rc::new(tokio::sync::Mutex::new(ChatSession {
                profile,
                thinking,
                incognito,
                conversation_id,
            })),
        );
        Ok(CreatedSession {
            session_id: id,
            meta: Some(meta),
        })
    }

    async fn prompt(
        &self,
        session_id: &str,
        text: String,
        turn: &Turn,
    ) -> Result<TurnEnd, ProviderError> {
        let session = self.sessions.borrow().get(session_id).cloned().ok_or_else(|| {
            ProviderError::not_found("unknown_session", format!("no session {session_id}"))
        })?;
        let mut st = session.lock().await;
        let display = self.display()?;

        // The turn runs on a blocking thread (the host client is
        // synchronous); its events come back over a channel.
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<Value>();
        let hosts = self.hosts.clone();
        let (service, profile, timeout, thinking, incognito) = (
            self.args.service,
            st.profile.clone(),
            self.args.turn_timeout,
            st.thinking,
            st.incognito,
        );
        let continuation = ChatContinuation {
            conversation_id: st.conversation_id.clone(),
            continue_session: false,
        };
        let key = session_id.to_owned();
        // A conversation's first message carries the preamble.
        let text = if st.conversation_id.is_none() {
            crate::cloud::acp_agent::with_preamble(self.preamble.as_deref(), text)
        } else {
            text
        };
        let mut worker = tokio::task::spawn_blocking(move || {
            let mut on_spawn = |pid: u32| {
                if let Ok(mut h) = hosts.lock() {
                    h.insert(key.clone(), pid);
                }
            };
            let mut on_event = |event: &Value| {
                let _ = tx.send(event.clone());
            };
            let result = submit_chat_turn(
                &text,
                service,
                &profile,
                timeout,
                true,
                false,
                thinking,
                &continuation,
                &crate::browser_engine::BrowserEngine::Electron,
                incognito,
                &display,
                &mut on_spawn,
                &mut on_event,
            );
            if let Ok(mut h) = hosts.lock() {
                h.remove(&key);
            }
            result
        });

        let mut mapper = ChatMapper::new();
        let mut sent_text = false;
        let mut failure: Option<ProviderError> = None;
        let outcome = loop {
            tokio::select! {
                event = rx.recv() => {
                    let Some(event) = event else { continue };
                    let (updates, end) = mapper.map(&event);
                    for update in updates {
                        sent_text |= matches!(update, SessionUpdate::AgentMessageChunk { .. });
                        turn.update(update).await;
                    }
                    if let Some(ChatEnd::Failed { error, code }) = end {
                        failure = Some(ProviderError::provider(
                            code.map(|c| c.to_lowercase()).unwrap_or_else(|| "chat_failed".to_owned()),
                            error,
                        ));
                    }
                }
                joined = &mut worker => break joined,
                cancelled = turn.sleep(std::time::Duration::from_secs(3600)) => {
                    if cancelled {
                        self.kill_host(session_id);
                        let _ = (&mut worker).await;
                        return Ok(TurnEnd::cancelled());
                    }
                }
            }
        };
        // Events sent just before the answer.
        while let Ok(event) = rx.try_recv() {
            for update in mapper.map(&event).0 {
                sent_text |= matches!(update, SessionUpdate::AgentMessageChunk { .. });
                turn.update(update).await;
            }
        }
        let response = match outcome {
            Ok(Ok(response)) => response,
            Ok(Err(error)) if is_authentication_error(&error) => {
                return Err(ProviderError::new(
                    ErrorKind::AuthRequired,
                    "not_authenticated",
                    format!(
                        "the browser profile is not signed in to {}: {error}",
                        service_name(self.args.service)
                    ),
                ));
            }
            Ok(Err(error)) => {
                return Err(failure
                    .unwrap_or_else(|| ProviderError::provider("chat_failed", error.to_string())));
            }
            Err(join) => {
                return Err(ProviderError::provider("chat_failed", join.to_string()));
            }
        };
        if let Some(failure) = failure {
            return Err(failure);
        }
        // A host that streamed no text still answers with the whole reply.
        if !sent_text && !response.content.is_empty() {
            turn.update(SessionUpdate::AgentMessageChunk {
                content: response.content.clone().into(),
            })
            .await;
        }
        if response.conversation_id.is_some() {
            st.conversation_id = response.conversation_id.clone();
        }
        let chat = json!({
            "service": service_name(self.args.service),
            "conversationId": st.conversation_id,
            "model": response.model.clone().or_else(|| mapper.model().map(str::to_owned)),
        });
        turn.update(SessionUpdate::SessionInfoUpdate(SessionInfoUpdate {
            title: None,
            updated_at: None,
            meta: Some(harbor_meta("chat", chat.clone())),
        }))
        .await;
        Ok(TurnEnd::end_turn(Some(harbor_meta("chat", chat))))
    }

    async fn cancel(&self, session_id: &str) {
        self.kill_host(session_id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn thinking_levels_parse_as_the_config_spells_them() {
        assert_eq!(thinking_of("deep-think").unwrap(), ThinkingLevel::DeepThink);
        assert_eq!(
            thinking_of("bogus").unwrap_err().code,
            "invalid_thinking_level"
        );
    }
}
