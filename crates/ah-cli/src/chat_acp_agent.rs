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
//!
//! `session/load` attaches to an existing conversation by id or URL
//! (`specs/Cloud-Session-Event-Capture.md` CACP-AREQ2): the automation host's
//! `attachSession` answers its history, replayed as `session/update`s before
//! `session/load` returns, and its `observeSessionEvents` notifications then
//! follow as live updates ([`crate::chat_attach`]). `_ah/chat/detach` stops
//! observing without touching the remote conversation; a prompt to a loaded
//! session continues the conversation as any other turn does.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use agent_client_protocol::{SessionInfoUpdate, SessionUpdate};
use ah_config_types::ask::ThinkingLevel;
use ah_provider_acp::chat::{ChatEnd, ChatMapper};
use ah_provider_acp::{
    AgentDescription, CreatedSession, ErrorKind, LoadSessionInput, NewSessionInput,
    ProviderBackend, ProviderError, SessionUpdater, Turn, TurnEnd, harbor_meta,
};
use clap::Args;
use serde_json::{Value, json};

use crate::chat_attach::{AttachFailure, AttachRequest, ChatAttachment, display_text};
use crate::cloud_coding::{
    ChatContinuation, ChatService, is_authentication_error, submit_chat_turn,
};

/// The extension method that stops observing a loaded session
/// (`{"sessionId": …}`); the remote conversation is left as it is.
pub const METHOD_DETACH: &str = "_ah/chat/detach";

/// How often the attach thread checks whether it was asked to stop.
const OBSERVE_TICK: Duration = Duration::from_millis(200);

/// How long a detach waits for the host to answer.
const DETACH_WAIT: Duration = Duration::from_secs(60);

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
    /// The live observation of a session `session/load` attached to.
    attached: Option<Attached>,
}

/// A loaded session's live observation: the thread that owns the host, and
/// the task that turns its events into `session/update`s.
struct Attached {
    stop: Arc<AtomicBool>,
    /// The host's `detachSession` answer, once the thread stopped.
    done: Option<tokio::sync::oneshot::Receiver<Result<Value, String>>>,
    forwarder: tokio::task::JoinHandle<()>,
}

/// The `session/update` of one replayed history item.
fn history_update(item: &Value) -> Option<SessionUpdate> {
    let (role, text) = display_text(item)?;
    if text.is_empty() {
        return None;
    }
    Some(if role == "user" {
        SessionUpdate::UserMessageChunk {
            content: text.into(),
        }
    } else {
        SessionUpdate::AgentMessageChunk {
            content: text.into(),
        }
    })
}

/// The `session/update`s of one live event: a person's message typed on the
/// provider's page is a user chunk; everything else is the host's chat
/// stream, mapped as a turn's events are.
fn live_updates(mapper: &mut ChatMapper, event: &Value) -> Vec<SessionUpdate> {
    if event.get("event").and_then(Value::as_str) == Some("user_message") {
        return history_update(event).into_iter().collect();
    }
    mapper.map(event).0
}

/// Forward live events to the client until the attach thread stops.
async fn forward_live(
    updater: SessionUpdater,
    mut events: tokio::sync::mpsc::UnboundedReceiver<Value>,
) {
    let mut mapper = ChatMapper::new();
    while let Some(event) = events.recv().await {
        for update in live_updates(&mut mapper, &event) {
            updater.update(update).await;
        }
    }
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
            // `session/load` attaches to an existing conversation by id or
            // URL, replays its history and follows it live (CACP-AREQ2).
            load_session: true,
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
                attached: None,
            })),
        );
        Ok(CreatedSession {
            session_id: id,
            meta: Some(meta),
        })
    }

    async fn load_session(
        &self,
        session_id: &str,
        input: LoadSessionInput,
        turn: &Turn,
    ) -> Result<(), ProviderError> {
        if self.sessions.borrow().contains_key(session_id) {
            return Err(ProviderError::invalid(
                "session_loaded",
                format!("session {session_id} is already open on this connection"),
            ));
        }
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
        // The conversation is named by `_meta` (an id or a URL), else by the
        // session id itself.
        let target = text("targetUrlOrId").unwrap_or(session_id).to_owned();
        let request = AttachRequest {
            service: self.args.service,
            target: target.clone(),
            profile: self.profile()?,
            cursor: text("cursor").map(str::to_owned),
        };
        let display = self.display()?;
        let hosts = self.hosts.clone();
        let host_key = format!("{session_id}#attach");
        let stop = Arc::new(AtomicBool::new(false));
        let (setup_tx, setup_rx) = tokio::sync::oneshot::channel();
        let (event_tx, event_rx) = tokio::sync::mpsc::unbounded_channel::<Value>();
        let (done_tx, done_rx) = tokio::sync::oneshot::channel();
        let thread_stop = stop.clone();
        let thread_request = request.clone();
        // The host client is synchronous and the observation lasts as long
        // as the session: a thread of its own, not the blocking pool.
        std::thread::Builder::new()
            .name(format!("chat-attach-{session_id}"))
            .spawn(move || {
                let mut on_spawn = |pid: u32| {
                    if let Ok(mut h) = hosts.lock() {
                        h.insert(host_key.clone(), pid);
                    }
                };
                let forget = |hosts: &Arc<Mutex<HashMap<String, u32>>>| {
                    if let Ok(mut h) = hosts.lock() {
                        h.remove(&host_key);
                    }
                };
                let mut attachment =
                    match ChatAttachment::attach(&thread_request, &display, &mut on_spawn) {
                        Ok(attachment) => attachment,
                        Err(failure) => {
                            forget(&hosts);
                            let _ = setup_tx.send(Err(failure));
                            return;
                        }
                    };
                let summary = (
                    attachment.history().to_vec(),
                    attachment.conversation_id().map(str::to_owned),
                    attachment.resolved_url().to_owned(),
                    attachment.automation_session_id().to_owned(),
                );
                if setup_tx.send(Ok(summary)).is_err() {
                    let _ = attachment.detach();
                    forget(&hosts);
                    return;
                }
                let outcome = loop {
                    if thread_stop.load(Ordering::SeqCst) {
                        break attachment.detach().map_err(|e| format!("{e:#}"));
                    }
                    match attachment.next_event(OBSERVE_TICK) {
                        Ok(Some(event)) => {
                            if event_tx.send(event).is_err() {
                                break attachment.detach().map_err(|e| format!("{e:#}"));
                            }
                        }
                        Ok(None) => {}
                        Err(error) => break Err(format!("{error:#}")),
                    }
                };
                forget(&hosts);
                drop(event_tx);
                let _ = done_tx.send(outcome);
            })
            .map_err(|e| ProviderError::provider("attach_failed", e.to_string()))?;

        let (history, conversation_id, resolved_url, automation_session_id) = match setup_rx.await {
            Ok(Ok(summary)) => summary,
            Ok(Err(AttachFailure::LoginRequired { message, details })) => {
                return Err(ProviderError::new(
                    ErrorKind::AuthRequired,
                    crate::chat_attach::LOGIN_REQUIRED,
                    format!(
                        "the browser profile is not signed in to {}: {message}",
                        service_name(self.args.service)
                    ),
                )
                .with_details(details));
            }
            Ok(Err(AttachFailure::Other(error))) => {
                return Err(ProviderError::provider(
                    "attach_failed",
                    format!("{error:#}"),
                ));
            }
            Err(_) => {
                return Err(ProviderError::provider(
                    "attach_failed",
                    "the attach thread ended without an answer",
                ));
            }
        };
        // History first, in order; live events wait in the channel until it
        // is replayed, so none overtakes it.
        for item in &history {
            if let Some(update) = history_update(item) {
                turn.update(update).await;
            }
        }
        let forwarder = tokio::task::spawn_local(forward_live(turn.updater(), event_rx));
        let conversation_id =
            conversation_id.or_else(|| crate::chat_attach::conversation_id_of(&target));
        let chat = json!({
            "service": service_name(self.args.service),
            "conversationId": conversation_id,
            "resolvedUrl": resolved_url,
            "automationSessionId": automation_session_id,
            "replayed": history.len(),
        });
        turn.update(SessionUpdate::SessionInfoUpdate(SessionInfoUpdate {
            title: None,
            updated_at: None,
            meta: Some(harbor_meta("chat", chat)),
        }))
        .await;
        self.sessions.borrow_mut().insert(
            session_id.to_owned(),
            Rc::new(tokio::sync::Mutex::new(ChatSession {
                profile: request.profile,
                thinking: match self.args.thinking.as_deref() {
                    Some(level) => thinking_of(level)?,
                    None => ThinkingLevel::default(),
                },
                incognito: false,
                conversation_id,
                attached: Some(Attached {
                    stop,
                    done: Some(done_rx),
                    forwarder,
                }),
            })),
        );
        Ok(())
    }

    async fn ext_method(&self, method: &str, params: Value) -> Result<Value, ProviderError> {
        if method != METHOD_DETACH {
            return Err(ProviderError::invalid(
                "method_not_found",
                format!("{method} is not a method of this agent"),
            ));
        }
        let id = params.get("sessionId").and_then(Value::as_str).unwrap_or_default();
        let session = self.sessions.borrow().get(id).cloned().ok_or_else(|| {
            ProviderError::not_found("unknown_session", format!("no session {id}"))
        })?;
        let mut st = session.lock().await;
        let Some(mut attached) = st.attached.take() else {
            return Ok(json!({"detached": false, "remoteSessionClosed": false}));
        };
        attached.stop.store(true, Ordering::SeqCst);
        let host = match attached.done.take() {
            Some(done) => match tokio::time::timeout(DETACH_WAIT, done).await {
                Ok(Ok(Ok(answer))) => answer,
                Ok(Ok(Err(error))) => json!({"error": error}),
                Ok(Err(_)) | Err(_) => json!({"error": "the host did not answer the detach"}),
            },
            None => Value::Null,
        };
        // The thread dropped its sender: the forwarder drains and ends.
        let _ = tokio::time::timeout(DETACH_WAIT, &mut attached.forwarder).await;
        Ok(json!({"detached": true, "remoteSessionClosed": false, "host": host}))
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
