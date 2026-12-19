// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Inbound channel-message dispatcher.
//!
//! Runs as a background task alongside the REST server.  Drains
//! `ChannelRouter::subscribe_all()`, gates each `InboundMessage` against the
//! channel registration's configured `chat_id`, persists it to the
//! `channel_messages` table, resolves the chat's "current session"
//! (30 min idle window — new session when the gap exceeds it), hands the
//! message to a pluggable [`MessageHandler`] for processing, persists the
//! handler's reply, and routes it back through the same `ChannelRouter`
//! with `ConversationContext.thread_id` set from the inbound message id.
//!
//! The [`MessageHandler`] indirection lets production code wire in an
//! agent-spawning handler while the unit/L2 tests inject a scripted one.
//! The bundled [`AckHandler`] returns a canned acknowledgement — useful
//! as a default and as a smoke test that the inbound→outbound loop works
//! end-to-end without an agent runtime.

use ah_bot_manager::{
    CHAT_ROOM_BIND_SCOPE, ChatBindingStore, ChatRoomBindingStore, JtiSeenSet, StartTokenError,
    StartTokenSigner,
};
use ah_core::channel_registry::{ChannelRegistration, ChannelRegistry};
use ah_core::communication::{
    ChannelMessage, ChannelRouter, ChatKind, ConversationContext, InboundMessage, MessageId,
    Urgency,
};
use ah_local_db::{
    ChannelMessageDirection, ChannelMessageFilter, ChannelMessageRecord, ChannelMessageStore,
    Database, TenantContext, TenantId,
};
use ah_rest_api_contract::{
    GroupBufferMessage, Participant, ParticipantKind, ParticipantOrigin, ParticipantTrust,
    render_group_ambient_buffer,
};
use std::sync::Arc;
use std::time::Duration;
use tracing::{debug, info, warn};

/// Scope embedded in every M6 deep-link onboarding token (per-user
/// platform-bot binding).  M2 used `"telegram-bind"`; the M6 unification
/// rename made this network-agnostic so the same scope applies to
/// future Slack / Discord / Teams onboarding flows.
pub const CHAT_USER_BIND_SCOPE: &str = "user-bind";

/// Workspace-level access check used by the M7 `/connect <token>`
/// handler at consume time.
///
/// The room dispatcher re-verifies that the JWT's
/// `issued_to_ah_user_id` still has access to the named workspace
/// before inserting a `chat_room_bindings` row.  If access was revoked
/// between mint and consumption, the binding MUST NOT be created and
/// the JTI MUST NOT be marked seen (so the user can retry once access
/// is restored, before the token expires).  See
/// `External-Conversation-Routing.md` §"Authorization invariant".
///
/// Object-safe and async-friendly: implementors return a future from
/// `has_access`.  Slice 1 default is [`AllowAllAccess`] which gates only
/// on tenant membership (any tenant member can mint and consume a
/// room-token for any workspace in that tenant); Slice 2/3 will tighten
/// this to a real workspace-membership check once the membership table
/// surfaces in the relevant trait.
pub trait WorkspaceAccessCheck: Send + Sync {
    /// Return `true` when `ah_user_id` currently has access to the
    /// named `(org_id, workspace_id)`.  Concrete impls are expected
    /// to perform a fast DB lookup; long-running calls block dispatcher
    /// progress.
    fn has_access<'a>(
        &'a self,
        org_id: &'a str,
        workspace_id: &'a str,
        ah_user_id: &'a str,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<bool, anyhow::Error>> + Send + 'a>>;
}

/// Default [`WorkspaceAccessCheck`] used by the Slice 1 dispatcher: every
/// caller is treated as having access to every workspace in their
/// tenant.  Tests override this to simulate revoked-access scenarios.
#[derive(Debug, Default, Clone, Copy)]
pub struct AllowAllAccess;

impl WorkspaceAccessCheck for AllowAllAccess {
    fn has_access<'a>(
        &'a self,
        _tenant_id: &'a str,
        _workspace_id: &'a str,
        _ah_user_id: &'a str,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<bool, anyhow::Error>> + Send + 'a>>
    {
        Box::pin(async move { Ok(true) })
    }
}

/// One workspace choice rendered to the user in the M7 Slice 2 Flow B
/// picker.  The dispatcher uses `display_name` for the numbered list
/// shown in-room and persists `(org_id, workspace_id)` into
/// `chat_room_bindings` once the user selects an entry.
#[derive(Debug, Clone)]
pub struct WorkspaceChoice {
    /// Owning tenant id (UUID).
    pub org_id: String,
    /// Workspace id.
    pub workspace_id: String,
    /// Human-readable label rendered in the picker (e.g.
    /// `"acme/web"`).
    pub display_name: String,
}

/// Look up the workspaces the running user can bind a room to.
///
/// Used by the M7 Slice 2 Flow B picker: when a privately-bound user
/// runs `/connect` (no token) in a group, the dispatcher calls
/// [`Self::list_workspaces`] to discover what to put in the picker.
/// Each tenant the user belongs to may contribute multiple workspaces.
///
/// Object-safe and async-friendly.  Slice 2 ships an empty-list default
/// ([`EmptyWorkspaceList`]) so production paths fail closed until a
/// real impl lands; tests inject their own.
pub trait WorkspaceListLookup: Send + Sync {
    /// Return the workspaces `ah_user_id` can currently access.
    /// `platform_user_id` + `channel_type` are passed for adapters that
    /// surface the user's reachable workspaces via the platform
    /// (Slack's per-workspace identity, …); Slice 2's default impl
    /// ignores them.
    fn list_workspaces<'a>(
        &'a self,
        ah_user_id: &'a str,
        channel_type: &'a str,
        platform_user_id: &'a str,
    ) -> std::pin::Pin<
        Box<
            dyn std::future::Future<Output = Result<Vec<WorkspaceChoice>, anyhow::Error>>
                + Send
                + 'a,
        >,
    >;
}

/// Default [`WorkspaceListLookup`] used by the Slice 2 dispatcher when
/// no concrete impl is wired up.  Returns an empty list; the picker
/// then surfaces a polite "no workspaces available" reply.
#[derive(Debug, Default, Clone, Copy)]
pub struct EmptyWorkspaceList;

impl WorkspaceListLookup for EmptyWorkspaceList {
    fn list_workspaces<'a>(
        &'a self,
        _ah_user_id: &'a str,
        _channel_type: &'a str,
        _platform_user_id: &'a str,
    ) -> std::pin::Pin<
        Box<
            dyn std::future::Future<Output = Result<Vec<WorkspaceChoice>, anyhow::Error>>
                + Send
                + 'a,
        >,
    > {
        Box::pin(async move { Ok(Vec::new()) })
    }
}

/// Default [`crate::chat_rbac::PlatformRolesLookup`] used when an RBAC
/// policy is configured but the per-network roles lookup is missing.
/// Returns an empty role list — under an opt-in policy this surfaces as
/// `Deny`, which is the conservative default.  Production paths always
/// pair the policy with a real roles lookup (e.g.
/// [`crate::chat_rbac::TelegramRolesLookup`]).
#[derive(Debug, Default, Clone, Copy)]
struct EmptyRolesLookup;

#[async_trait::async_trait]
impl crate::chat_rbac::PlatformRolesLookup for EmptyRolesLookup {
    async fn get_roles(&self, _platform_user_id: &str, _room_id: &str) -> Vec<String> {
        Vec::new()
    }
}

/// In-memory short-lived store of pending Flow B pickers.
///
/// Keyed by `(channel_type, platform_chat_id, platform_user_id)`: each
/// user in each room can have at most one open picker.  Entries expire
/// after [`PickerState::TTL`] (5 minutes per the M7 brief) so a user who
/// abandons a picker doesn't leak state.
///
/// Cheap to clone (holds an `Arc<Mutex<...>>`).
#[derive(Debug, Clone, Default)]
pub struct PickerState {
    inner: Arc<std::sync::Mutex<std::collections::HashMap<PickerKey, PickerEntry>>>,
}

/// Composite key used by [`PickerState`].
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct PickerKey {
    channel_type: String,
    platform_chat_id: String,
    platform_user_id: String,
}

#[derive(Debug, Clone)]
struct PickerEntry {
    choices: Vec<WorkspaceChoice>,
    /// ah_user_id captured at picker-render time, so the consumption
    /// path can re-check workspace access without a second lookup.
    ah_user_id: String,
    /// Owning tenant id (mirrors the captured ah_user_id binding row).
    org_id: String,
    inserted_at: std::time::Instant,
}

impl PickerState {
    /// Time-to-live for pending pickers (5 minutes per the M7 brief).
    pub const TTL: Duration = Duration::from_secs(5 * 60);

    /// Construct a fresh, empty store.
    pub fn new() -> Self {
        Self::default()
    }

    /// Insert (or replace) a pending picker.  Returns the prior
    /// entry's choice count when overwriting, else `None`.
    pub fn insert(
        &self,
        channel_type: &str,
        platform_chat_id: &str,
        platform_user_id: &str,
        ah_user_id: &str,
        org_id: &str,
        choices: Vec<WorkspaceChoice>,
    ) -> Option<usize> {
        let mut map = self.inner.lock().expect("picker state lock");
        let key = PickerKey {
            channel_type: channel_type.to_string(),
            platform_chat_id: platform_chat_id.to_string(),
            platform_user_id: platform_user_id.to_string(),
        };
        let entry = PickerEntry {
            choices,
            ah_user_id: ah_user_id.to_string(),
            org_id: org_id.to_string(),
            inserted_at: std::time::Instant::now(),
        };
        let prior = map.insert(key, entry);
        prior.map(|e| e.choices.len())
    }

    /// Consume a pending picker.  Returns `None` when no entry exists,
    /// when the entry has expired (it's also evicted in that case), or
    /// when `n` falls outside the choice range (1-based).
    pub fn consume(
        &self,
        channel_type: &str,
        platform_chat_id: &str,
        platform_user_id: &str,
        n: usize,
    ) -> Option<ConsumedPick> {
        let key = PickerKey {
            channel_type: channel_type.to_string(),
            platform_chat_id: platform_chat_id.to_string(),
            platform_user_id: platform_user_id.to_string(),
        };
        let mut map = self.inner.lock().expect("picker state lock");
        let entry = map.remove(&key)?;
        if entry.inserted_at.elapsed() > Self::TTL {
            return None;
        }
        if n == 0 || n > entry.choices.len() {
            // Re-insert so the user can retry with a valid number.
            map.insert(key, entry);
            return None;
        }
        let choice = entry.choices[n - 1].clone();
        Some(ConsumedPick {
            choice,
            ah_user_id: entry.ah_user_id,
            org_id: entry.org_id,
        })
    }

    /// Slack-Chat M3: consume by `workspace_id` instead of by
    /// position.  The Block-Kit picker delivers a clicked button's
    /// `value` field which carries the workspace id directly — this
    /// avoids depending on the ordering of the choices vector.
    /// Returns `None` when no entry exists, the entry has expired
    /// (also evicted), or none of the entry's choices match the
    /// requested `workspace_id`.
    pub fn consume_by_workspace(
        &self,
        channel_type: &str,
        platform_chat_id: &str,
        platform_user_id: &str,
        workspace_id: &str,
    ) -> Option<ConsumedPick> {
        let key = PickerKey {
            channel_type: channel_type.to_string(),
            platform_chat_id: platform_chat_id.to_string(),
            platform_user_id: platform_user_id.to_string(),
        };
        let mut map = self.inner.lock().expect("picker state lock");
        let entry = map.remove(&key)?;
        if entry.inserted_at.elapsed() > Self::TTL {
            return None;
        }
        let position = entry.choices.iter().position(|c| c.workspace_id == workspace_id);
        let Some(pos) = position else {
            // Workspace not in the user's picker.  Re-insert so the
            // user can click a valid button before the TTL expires.
            map.insert(key, entry);
            return None;
        };
        let choice = entry.choices[pos].clone();
        Some(ConsumedPick {
            choice,
            ah_user_id: entry.ah_user_id,
            org_id: entry.org_id,
        })
    }

    /// Scan all pending pickers for a user (matching
    /// `channel_type` + `platform_user_id` regardless of room) and
    /// consume entry `n` on the most-recently-inserted one.  Returns
    /// the room key (the `platform_chat_id` the picker was opened
    /// against) alongside the consumed pick.
    ///
    /// IRC-Channel M2: PM follow-ups (`/connect <N>`) arrive without
    /// the channel context, so the dispatcher walks all pending
    /// pickers for the user to find the right room key.  Other
    /// adapters that DO know the room at pick time should keep using
    /// [`Self::consume`] instead.
    pub fn consume_by_user(
        &self,
        channel_type: &str,
        platform_user_id: &str,
        n: usize,
    ) -> Option<(String, ConsumedPick)> {
        let mut map = self.inner.lock().expect("picker state lock");
        // Find the most-recently-inserted matching entry that is also
        // still within the TTL.
        let now = std::time::Instant::now();
        let mut best: Option<(PickerKey, std::time::Instant)> = None;
        for (k, e) in map.iter() {
            if k.channel_type != channel_type || k.platform_user_id != platform_user_id {
                continue;
            }
            if now.duration_since(e.inserted_at) > Self::TTL {
                continue;
            }
            match &best {
                None => best = Some((k.clone(), e.inserted_at)),
                Some((_, ts)) if e.inserted_at > *ts => {
                    best = Some((k.clone(), e.inserted_at));
                }
                _ => {}
            }
        }
        let key = best.map(|(k, _)| k)?;
        let entry = map.remove(&key)?;
        if n == 0 || n > entry.choices.len() {
            // Re-insert so the user can retry with a valid number.
            let room_key = key.platform_chat_id.clone();
            map.insert(key, entry);
            let _ = room_key;
            return None;
        }
        let choice = entry.choices[n - 1].clone();
        Some((
            key.platform_chat_id.clone(),
            ConsumedPick {
                choice,
                ah_user_id: entry.ah_user_id,
                org_id: entry.org_id,
            },
        ))
    }

    /// Peek without consuming.  Used by tests; production callers go
    /// through [`Self::consume`].
    #[cfg(test)]
    pub fn peek_count(
        &self,
        channel_type: &str,
        platform_chat_id: &str,
        platform_user_id: &str,
    ) -> Option<usize> {
        let map = self.inner.lock().expect("picker state lock");
        let key = PickerKey {
            channel_type: channel_type.to_string(),
            platform_chat_id: platform_chat_id.to_string(),
            platform_user_id: platform_user_id.to_string(),
        };
        map.get(&key).map(|e| e.choices.len())
    }
}

/// What [`PickerState::consume`] returns when a valid number is picked.
#[derive(Debug, Clone)]
pub struct ConsumedPick {
    /// The picked workspace.
    pub choice: WorkspaceChoice,
    /// The ah_user_id that opened the picker (the dispatcher uses this
    /// to re-verify workspace access at consume time).
    pub ah_user_id: String,
    /// The tenant the binding will be inserted under.
    pub org_id: String,
}

/// Reply text shown to an unbound Telegram user who DMs the platform bot.
///
/// Hard-coded text rather than a config string: M2 is a single shared bot,
/// the app URL is fixed per-deployment, and tests assert on a stable
/// substring (`"Connect Telegram"`) — see `dispatcher_replies_with_link_hint_for_unbound_user`.
pub const TELEGRAM_LINK_HINT_TEMPLATE: &str = "Hi! This bot needs to be linked to your Agent Harbor account first. \
Open your app and go to Settings → Connect Telegram to mint a one-time link.";

/// Hooks the dispatcher needs to honor M2's deep-link onboarding flow on
/// the shared platform bot AND the M7 group-room `/connect` flow.
/// Bundled together so the constructor stays readable.
#[derive(Clone)]
pub struct PlatformBotHooks {
    /// Tenant-agnostic store of `(channel_type, platform_user_id) →
    /// tenant/user` bindings.  M6 renamed from `TelegramBindingStore`
    /// to support every chat network.
    pub bindings: Arc<ChatBindingStore>,
    /// Start-token signer for verifying `/start <token>` AND
    /// `/connect <token>` payloads (both reuse the same Ed25519 key
    /// material; only the JWT `scope` claim differs).
    pub start_token_signer: Arc<StartTokenSigner>,
    /// Persistent JTI seen-set so replays are caught across restarts.
    pub start_token_seen: Arc<dyn JtiSeenSet>,
    /// M7 Slice 1: per-room workspace pinning store, consulted by the
    /// dispatcher on every group inbound.  `None` (legacy) disables the
    /// group-room path — all inbound is routed through the existing
    /// per-user binding lookup regardless of chat type.
    #[allow(missing_docs)] // (the field doc above covers it)
    pub room_bindings: Option<Arc<ChatRoomBindingStore>>,
    /// M7 Slice 1: workspace-level access check called at
    /// `/connect <token>` consume time to re-verify the issuer's
    /// authorization.  `None` falls back to [`AllowAllAccess`] (every
    /// caller has access).  See the trait doc for the role this plays
    /// in the "rejection is final" invariant.
    pub workspace_access: Option<Arc<dyn WorkspaceAccessCheck>>,
    /// M7 Slice 2: list of workspaces the inbound user can pick in the
    /// Flow B in-room picker (`/connect` no-token).  `None` falls back
    /// to [`EmptyWorkspaceList`] — the picker then replies with a
    /// "no workspaces available" hint.
    pub workspace_list: Option<Arc<dyn WorkspaceListLookup>>,
    /// M7 Slice 2: shared short-lived store of pending Flow B pickers.
    /// `None` disables the picker; the dispatcher then treats `/connect`
    /// (no token) as a no-op apart from buffering the message.
    pub picker_state: Option<PickerState>,
    /// M7 Slice 2: group-chat attention classifier (buffer vs. invoke).
    /// `None` falls back to "always invoke" behaviour (Slice 1
    /// compatibility); production paths populate this from the
    /// platform-bot's `getMe()`.
    pub attention: Option<Arc<crate::group_attention::AttentionClassifier>>,
    /// M7 Slice 3: per-workspace RBAC policy.  Consulted on every
    /// `Attention::Invoke` to decide Allow/Deny.  `None` falls back to
    /// "always allow as operator" — equivalent to the spec's default
    /// policy when the mapping table is empty.  Production paths
    /// populate this with a policy backed by the real
    /// [`ah_bot_manager::ChatRbacStore`].
    pub rbac_policy: Option<Arc<crate::chat_rbac::ChatRbacPolicy>>,
    /// M7 Slice 3: adapter-provided "what platform roles does this
    /// user hold in this room?" lookup.  Wired up in tandem with
    /// `rbac_policy`; if `rbac_policy` is `Some` but this is `None`
    /// (misconfiguration) the policy's role lookup yields an empty
    /// list, which under an opt-in policy means Deny.
    pub roles_lookup: Option<Arc<dyn crate::chat_rbac::PlatformRolesLookup>>,
}

/// Time gap that ends an inbound chat session.  A new inbound message
/// arriving more than this long after the last message in the same
/// conversation starts a fresh session id.
pub const SESSION_IDLE_WINDOW: Duration = Duration::from_secs(30 * 60);

/// Return `Some(token)` when the message body looks like Telegram's
/// `/start <token>` deep-link payload.  Accepts the canonical form
/// (literal `/start ` prefix + non-whitespace token) and tolerates the
/// `@BotName` suffix on the command keyword (e.g.
/// `/start@AgentHarborBot foo`).  Strict on the keyword itself —
/// `/starting` and similar do NOT match.
pub fn parse_start_command(content: &str) -> Option<&str> {
    parse_command_with_arg(content, "/start")
}

/// M7: return `Some(token)` when the message body looks like
/// `/connect <token>` (the group-room Flow A binding command).  Mirrors
/// [`parse_start_command`]'s `@bot` tolerance and strict-keyword
/// matching so `/connecting` (or similar) does not match.  Returning
/// `Some("")` is impossible — empty/missing argument yields `None`.
///
/// M7 Slice 2 adds the no-arg `/connect` form (Flow B picker); use
/// [`is_bare_connect_command`] to detect that variant.
pub fn parse_connect_command(content: &str) -> Option<&str> {
    parse_command_with_arg(content, "/connect")
}

/// M7 Slice 2: return `true` when the message is `/connect` (or
/// `/connect@<bot>`) with NO argument.  This is the Flow B trigger —
/// opens the in-room workspace picker for the running user.
pub fn is_bare_connect_command(content: &str) -> bool {
    let trimmed = content.trim();
    // Accept the literal command (with optional `@bot` suffix) and
    // nothing else.
    let after = match trimmed.strip_prefix("/connect") {
        Some(s) => s,
        None => return false,
    };
    match after.chars().next() {
        None => true,
        Some('@') => {
            // `/connect@bot` with nothing after is also bare.
            match after.find(char::is_whitespace) {
                Some(idx) => after[idx..].trim().is_empty(),
                None => true,
            }
        }
        Some(c) if c.is_whitespace() => after.trim().is_empty(),
        Some(_) => false,
    }
}

/// M7 Slice 2: parse a message body as a Flow-B picker selection.
///
/// Accepts:
/// - a pure numeric reply (`"1"`, `"  2  "`) → that number,
/// - `/connect <N>` (with optional `@bot` suffix) → that number,
///
/// Returns `None` for anything else.
pub fn parse_picker_number(content: &str) -> Option<usize> {
    let trimmed = content.trim();
    if let Ok(n) = trimmed.parse::<usize>() {
        return Some(n);
    }
    let arg = parse_connect_command(content)?;
    arg.trim().parse::<usize>().ok()
}

fn parse_command_with_arg<'a>(content: &'a str, command: &str) -> Option<&'a str> {
    let trimmed = content.trim();
    let after = trimmed.strip_prefix(command)?;
    let first = after.chars().next();
    let rest = match first {
        None => return None,
        Some(c) if c.is_whitespace() => after,
        Some('@') => match after.find(char::is_whitespace) {
            Some(idx) => &after[idx..],
            None => "",
        },
        Some(_) => return None,
    };
    let token = rest.trim();
    if token.is_empty() { None } else { Some(token) }
}

/// What a [`MessageHandler`] returns when asked to process an inbound message.
#[derive(Debug, Clone)]
pub struct HandlerReply {
    /// Text to deliver to the user via the channel router.  Empty means "no
    /// reply" (handler chose not to respond).
    pub content: String,
    /// Optional title prefix (rendered by some channels as bold).
    pub title: Option<String>,
    /// Urgency for routing.
    pub urgency: Urgency,
}

impl HandlerReply {
    pub fn text(content: impl Into<String>) -> Self {
        Self {
            content: content.into(),
            title: None,
            urgency: Urgency::Normal,
        }
    }
}

/// Per-inbound-message context handed to a [`MessageHandler`].
#[derive(Debug, Clone)]
pub struct HandlerContext {
    /// Resolved session id for this chat turn-cluster.
    pub session_id: String,
    /// The matched channel registration (so handlers can read `agent`,
    /// `workspace`, `model`).
    pub registration: ChannelRegistration,
    /// Tenant the registry/store are scoped to.
    pub tenant: TenantContext,
    /// Multi-Participant M2 (deliverable 3): the inbound sender resolved to a
    /// [`ParticipantKind::ChannelParticipant`] with trust following the RBAC
    /// decision. `None` on the legacy per-user / non-RBAC paths. A handler that
    /// drives a session delivers the message via `Session::deliver_as(sender)`.
    pub sender: Option<Participant>,
    /// Multi-Participant M2 (deliverable 4): the recent buffered, un-addressed
    /// group messages rendered as a run of per-sender attributed lines
    /// (`render_group_ambient_buffer`), so an invoked handler can hand the agent
    /// the ambient turn-cluster as attributed context rather than an anonymous
    /// block. `None` when there is no buffered context (DM / legacy path).
    pub ambient_buffer: Option<String>,
    /// The `channel_messages` row the dispatcher recorded the inbound
    /// message as, when it recorded one (conversation dispatch keeps it on
    /// the dispatch it records).
    pub inbound_message_id: Option<i64>,
}

impl HandlerContext {
    /// Build a context for the common path (no resolved channel participant, no
    /// ambient buffer). The M2 group-invoke path augments the result with
    /// [`HandlerContext::sender`] and [`HandlerContext::ambient_buffer`].
    pub fn new(
        session_id: impl Into<String>,
        registration: ChannelRegistration,
        tenant: TenantContext,
    ) -> Self {
        Self {
            session_id: session_id.into(),
            registration,
            tenant,
            sender: None,
            ambient_buffer: None,
            inbound_message_id: None,
        }
    }
}

/// Pluggable processor for inbound channel messages.
///
/// Returning `Ok(None)` means "don't reply through the channel" — useful
/// for handlers that route the work elsewhere (e.g. into a long-running
/// agent session that will produce replies asynchronously through the
/// session-event subscription path).
#[async_trait::async_trait]
pub trait MessageHandler: Send + Sync {
    async fn handle(
        &self,
        message: &InboundMessage,
        ctx: &HandlerContext,
    ) -> anyhow::Result<Option<HandlerReply>>;
}

/// Trivial default handler that acknowledges every inbound message with a
/// canned reply.  Useful as a smoke handler in tests and as a stand-in
/// when no real agent is wired up yet.
pub struct AckHandler;

#[async_trait::async_trait]
impl MessageHandler for AckHandler {
    async fn handle(
        &self,
        message: &InboundMessage,
        _ctx: &HandlerContext,
    ) -> anyhow::Result<Option<HandlerReply>> {
        Ok(Some(HandlerReply::text(format!(
            "Received: {}",
            message.content
        ))))
    }
}

/// Background dispatcher for inbound channel messages.
pub struct ChannelInboundDispatcher {
    db: Arc<Database>,
    router: Arc<ChannelRouter>,
    registry: ChannelRegistry,
    tenant: TenantContext,
    handler: Arc<dyn MessageHandler>,
    /// Override the idle window (tests use seconds; production uses
    /// `SESSION_IDLE_WINDOW`).
    idle_window: Duration,
    /// M2: per-channel `purpose` markers.  `Some("platform")` means the
    /// dispatcher should route by `telegram_user_bindings` lookup rather
    /// than the M0-era static chat_id gate.  Keyed by `channel_type`.
    purposes: std::collections::HashMap<String, String>,
    /// M2 platform-bot hooks.  When `None`, the dispatcher falls back to
    /// the M0/M1 chat_id-gated behavior.
    platform_hooks: Option<PlatformBotHooks>,
    /// M5: when this dispatcher belongs to a branded-bot worker (per
    /// `BotSupervisor`), the channels row id is recorded here so the
    /// `/start <token>` handler can require `claims.bot_channel_id ==
    /// Some(this_row_id)`.  When `None`, the dispatcher accepts any
    /// token whose `bot_channel_id` is `None` (M2 platform-bot path).
    bot_channel_id: Option<String>,
    /// The organizations this dispatcher dispatched conversation messages
    /// for: its own, and every binding-resolved tenant since it started. Its
    /// conversation delivery serves them.
    delivery_scope: crate::conversation_dispatch::DeliveryScope,
    /// Conversation dispatch (WA5): when set, the handler is a
    /// [`crate::conversation_dispatch::ConversationTaskHandler`] on this
    /// server and [`Self::run`] delivers its replies.
    conversation_state: Option<crate::state::AppState>,
}

impl ChannelInboundDispatcher {
    pub fn new(
        db: Arc<Database>,
        router: Arc<ChannelRouter>,
        registry: ChannelRegistry,
        tenant: TenantContext,
        handler: Arc<dyn MessageHandler>,
    ) -> Self {
        let delivery_scope =
            crate::conversation_dispatch::DeliveryScope::new(tenant.org_id().as_str());
        Self {
            db,
            router,
            registry,
            tenant,
            handler,
            idle_window: SESSION_IDLE_WINDOW,
            purposes: std::collections::HashMap::new(),
            platform_hooks: None,
            bot_channel_id: None,
            delivery_scope,
            conversation_state: None,
        }
    }

    /// M5: tag this dispatcher with the `channels` row id it serves.
    /// Used by branded-bot workers so the `/start` handler can enforce
    /// per-team start-token scoping (a token minted for team A's bot
    /// cannot be redeemed via team B's bot).
    pub fn with_bot_channel_id(mut self, channel_id: impl Into<String>) -> Self {
        self.bot_channel_id = Some(channel_id.into());
        self
    }

    /// Test-only override for the session-idle window.
    pub fn with_idle_window(mut self, window: Duration) -> Self {
        self.idle_window = window;
        self
    }

    /// Mark a channel type as a platform bot (M2: deep-link onboarding).
    /// The dispatcher then routes incoming messages on that channel by
    /// looking up `telegram_user_id` in [`PlatformBotHooks::bindings`]
    /// instead of matching on the static `chat_id`.
    pub fn with_platform_purpose(mut self, channel_type: impl Into<String>) -> Self {
        self.purposes.insert(channel_type.into(), "platform".to_string());
        self
    }

    /// Install the M2 platform-bot hooks (binding store, start-token
    /// signer, JTI seen-set).  Without these hooks the dispatcher treats
    /// every channel as a legacy chat_id-gated row.
    pub fn with_platform_hooks(mut self, hooks: PlatformBotHooks) -> Self {
        self.platform_hooks = Some(hooks);
        self
    }

    /// Replace the handler.  Used by `Server::with_chat_handler` so tests
    /// can keep the dispatcher's registry/db wiring but inject a scripted
    /// message processor.
    pub fn replace_handler(mut self, handler: Arc<dyn MessageHandler>) -> Self {
        self.handler = handler;
        self
    }

    /// Conversation dispatch (WA5): every inbound message becomes a task
    /// through admission on `state`'s server
    /// ([`crate::conversation_dispatch::ConversationTaskHandler`]), and the
    /// replies are delivered in order by the delivery [`Self::run`] (or the
    /// caller, through [`Self::conversation_delivery`]) runs beside the
    /// dispatch loop.
    pub fn with_conversation_dispatch(mut self, state: crate::state::AppState) -> Self {
        self.handler = Arc::new(crate::conversation_dispatch::ConversationTaskHandler::new(
            state.clone(),
        ));
        self.conversation_state = Some(state);
        self
    }

    /// The reply delivery of this dispatcher's conversations, when it
    /// dispatches them onto tasks ([`Self::with_conversation_dispatch`]):
    /// replies are posted through this dispatcher's router and recorded in
    /// its message store.
    pub fn conversation_delivery(
        &self,
    ) -> Option<crate::conversation_dispatch::ConversationDelivery> {
        let state = self.conversation_state.clone()?;
        // Exactly the channels this dispatcher's router posts through: a
        // dispatch another bot of the organization received is that bot's to
        // answer.
        Some(crate::conversation_dispatch::ConversationDelivery::new(
            state,
            self.delivery_scope.clone(),
            self.registry.channels.values().cloned(),
            Arc::new(RouterReplySink {
                db: self.db.clone(),
                router: self.router.clone(),
            }),
        ))
    }

    /// Run the dispatch loop until the inbound stream closes.
    ///
    /// Returns `Ok(())` when the underlying channel router drops the
    /// inbound stream (process shutdown).  Per-message handler errors are
    /// logged and do not stop the loop.
    pub async fn run(self) -> anyhow::Result<()> {
        let Some(mut inbound) = self.router.subscribe_all() else {
            info!("no inbound-capable channels; chat dispatcher exiting");
            return Ok(());
        };

        info!(
            channels = ?self.registry.channels.keys().collect::<Vec<_>>(),
            "channel inbound dispatcher started"
        );
        // Conversation dispatch delivers its replies beside the loop, for as
        // long as the loop runs.
        let delivery = self
            .conversation_delivery()
            .map(|delivery| AbortOnDrop(tokio::spawn(delivery.run())));
        while let Some(msg) = inbound.recv().await {
            if let Err(e) = self.handle_one(msg).await {
                warn!(error = %e, "channel inbound dispatch error");
            }
        }
        drop(delivery);
        info!("channel inbound dispatcher stopped");
        Ok(())
    }

    /// Test seam: process a single message synchronously.
    pub async fn handle_one(&self, msg: InboundMessage) -> anyhow::Result<()> {
        debug!(
            channel = %msg.channel_type,
            sender = %msg.sender,
            "dispatcher received inbound message"
        );
        let Some(conv) = msg.conversation.clone() else {
            debug!("inbound message has no ConversationContext; dropping");
            return Ok(());
        };

        // M2 fork: when the channel is the platform bot, route by
        // telegram_user_bindings lookup instead of the M0 chat_id gate.
        // /start commands carve out their own subpath that mints/refreshes
        // the binding.
        if self.is_platform_channel(&msg.channel_type) {
            return self.handle_platform_inbound(msg, conv).await;
        }

        let registration = match self.matching_registration(&msg, &conv) {
            Some(r) => r,
            None => {
                debug!(
                    channel = %msg.channel_type,
                    conversation = %conv.conversation_id,
                    "no matching channel registration; dropping inbound message"
                );
                return Ok(());
            }
        };

        self.dispatch_to_handler(msg, conv, registration, self.tenant.clone()).await
    }

    /// Shared "we have a tenant, drive the agent" path used by both the
    /// legacy chat_id-gated and the M2 binding-routed branches.
    async fn dispatch_to_handler(
        &self,
        msg: InboundMessage,
        conv: ConversationContext,
        registration: ChannelRegistration,
        target_tenant: TenantContext,
    ) -> anyhow::Result<()> {
        let store = ChannelMessageStore::new(self.db.pool(), &target_tenant);

        let session_id = self
            .resolve_session_id(&store, &msg.channel_type, &conv.conversation_id)
            .await?;

        let inbound_message_id = store
            .insert(&ChannelMessageRecord {
                id: 0,
                channel_type: msg.channel_type.clone(),
                conversation_id: conv.conversation_id.clone(),
                external_message_id: conv.thread_id.clone(),
                timestamp: msg.timestamp as i64,
                direction: ChannelMessageDirection::Inbound,
                sender: msg.sender.clone(),
                content: msg.content.clone(),
                session_id: Some(session_id.clone()),
                created_at: String::new(),
            })
            .await?;

        self.delivery_scope.add(target_tenant.org_id().as_str());
        let mut ctx = HandlerContext::new(
            session_id.clone(),
            registration.clone(),
            target_tenant.clone(),
        );
        ctx.inbound_message_id = Some(inbound_message_id);

        let reply = match self.handler.handle(&msg, &ctx).await {
            Ok(Some(reply)) => reply,
            Ok(None) => return Ok(()),
            Err(e) => return Err(e),
        };

        if reply.content.is_empty() {
            return Ok(());
        }

        self.route_reply(&msg, &conv, reply, &session_id, &store).await
    }

    async fn route_reply(
        &self,
        msg: &InboundMessage,
        conv: &ConversationContext,
        reply: HandlerReply,
        session_id: &str,
        store: &ChannelMessageStore<'_>,
    ) -> anyhow::Result<()> {
        let outbound = ChannelMessage {
            id: MessageId::new(),
            content: reply.content.clone(),
            urgency: reply.urgency,
            title: reply.title.clone(),
            category: Some("chat_reply".to_string()),
            conversation: Some(ConversationContext {
                conversation_id: conv.conversation_id.clone(),
                thread_id: conv.thread_id.clone(),
                channel_type: msg.channel_type.clone(),
                reply_to: None,
                chat_kind: conv.chat_kind,
            }),
        };

        let routed = self.router.route_to_channel(&msg.channel_type, &outbound);
        let outbound_ts = chrono::Utc::now().timestamp();
        store
            .insert(&ChannelMessageRecord {
                id: 0,
                channel_type: msg.channel_type.clone(),
                conversation_id: conv.conversation_id.clone(),
                external_message_id: None,
                timestamp: outbound_ts,
                direction: ChannelMessageDirection::Outbound,
                sender: "agent".to_string(),
                content: reply.content,
                session_id: Some(session_id.to_string()),
                created_at: String::new(),
            })
            .await?;

        if let Err(e) = routed {
            warn!(error = %e, "outbound chat reply not delivered through router");
        }
        Ok(())
    }

    fn is_platform_channel(&self, channel_type: &str) -> bool {
        self.purposes.get(channel_type).map(|s| s == "platform").unwrap_or(false)
    }

    /// Multi-Participant M2 (deliverable 4): read the recent buffered,
    /// un-addressed inbound messages for a conversation — the ambient
    /// turn-cluster in the linked chat that arrived *before* `before_timestamp`
    /// (the current invoking message's timestamp) and within the dispatcher's
    /// idle window of it — and render them as a run of per-sender attributed
    /// lines via [`render_group_ambient_buffer`], so the agent reads the ambient
    /// turn-cluster with attribution rather than as an anonymous block.
    ///
    /// Returns `Ok(None)` when there is no buffered context. Each buffered
    /// sender is framed as an `Untrusted` [`ParticipantKind::ChannelParticipant`]
    /// (un-addressed ambient chatter is data, not per-message-RBAC-resolved
    /// instructions); the invoking message itself is excluded by the timestamp
    /// bound. The lookback is scoped by the conversation + idle window rather
    /// than the resolved session id, because session bucketing keys off
    /// wall-clock recency and would otherwise split a single live turn-cluster.
    pub async fn assemble_ambient_buffer(
        &self,
        store: &ChannelMessageStore<'_>,
        channel_type: &str,
        conversation_id: &str,
        before_timestamp: u64,
    ) -> anyhow::Result<Option<String>> {
        let before = before_timestamp as i64;
        let since = before.saturating_sub(self.idle_window.as_secs() as i64);
        let rows = store
            .list(&ChannelMessageFilter {
                channel_type: Some(channel_type.to_string()),
                conversation_id: Some(conversation_id.to_string()),
                session_id: None,
                since_timestamp: Some(since),
                limit: None,
            })
            .await?;

        let buffered: Vec<GroupBufferMessage> = rows
            .into_iter()
            .filter(|r| matches!(r.direction, ChannelMessageDirection::Inbound))
            .filter(|r| r.timestamp < before)
            .map(|r| {
                let from = Participant {
                    participant_id: r.sender.clone(),
                    kind: ParticipantKind::ChannelParticipant,
                    display_name: r.sender.clone(),
                    ah_user_id: None,
                    trust: ParticipantTrust::Untrusted,
                    origin: ParticipantOrigin {
                        channel: Some(r.channel_type.clone()),
                        platform_handle: Some(r.sender.clone()),
                        peer_session_id: None,
                        peer_host: None,
                    },
                };
                GroupBufferMessage::new(from, r.content)
            })
            .collect();

        if buffered.is_empty() {
            return Ok(None);
        }
        Ok(Some(render_group_ambient_buffer(&buffered)))
    }

    /// M5: enforce per-team start-token scoping.
    ///
    /// - When the dispatcher carries no `bot_channel_id` (it's the
    ///   platform-bot dispatcher), accept only tokens whose
    ///   `bot_channel_id` claim is `None` (platform-bot tokens).
    /// - When the dispatcher belongs to a branded-bot row, accept
    ///   only tokens whose `bot_channel_id` claim equals the row id.
    fn start_token_scope_matches(&self, claims: &ah_bot_manager::StartTokenClaims) -> bool {
        match (&self.bot_channel_id, &claims.bot_channel_id) {
            (None, None) => true,
            (Some(our_id), Some(claim_id)) => our_id == claim_id,
            _ => false,
        }
    }

    /// M2 platform-bot dispatch path.
    async fn handle_platform_inbound(
        &self,
        msg: InboundMessage,
        conv: ConversationContext,
    ) -> anyhow::Result<()> {
        let Some(hooks) = self.platform_hooks.as_ref().cloned() else {
            // Mis-configuration: caller declared a platform purpose but
            // never installed the hooks.  Refuse to route in either
            // direction so we don't leak bindings the operator hasn't
            // wired up.
            warn!(
                channel = %msg.channel_type,
                "platform purpose configured but PlatformBotHooks missing; dropping inbound"
            );
            return Ok(());
        };

        // Find the matching registration: for the platform bot, any
        // active registration with the same channel_type counts (we
        // don't gate on chat_id).
        let registration = self.registry.channels.get(&msg.channel_type).cloned();
        let Some(registration) = registration else {
            debug!(
                channel = %msg.channel_type,
                "no platform-bot registration; dropping"
            );
            return Ok(());
        };

        // M7 Slice 1: fork on the inbound chat type.  Group-style chats
        // (Group / Supergroup / Channel) consult `chat_room_bindings`;
        // private chats (and any message without a chat_kind, for back-
        // compat) consult the existing per-user `chat_user_bindings`.
        let is_group = conv.chat_kind.map(ChatKind::is_group).unwrap_or(false);
        if is_group {
            return self.handle_group_inbound(msg, conv, hooks, registration).await;
        }

        // `/start <token>` carves out an onboarding subpath that ignores
        // any pre-existing binding for this user.
        if let Some(token) = parse_start_command(&msg.content) {
            return self.handle_start_command(token, &msg, &conv, &hooks, &registration).await;
        }

        // Otherwise we need a binding for this (channel_type,
        // platform_user_id).  Without one, reply with the hint and do
        // not dispatch.
        let Some(user_id) = msg.platform_user_id.as_deref() else {
            debug!("platform-bot inbound has no platform_user_id; dropping");
            return Ok(());
        };
        let channel_type = msg.channel_type.as_str();

        let binding = hooks
            .bindings
            .get_active(channel_type, user_id)
            .await
            .map_err(|e| anyhow::anyhow!("binding store lookup: {e}"))?;

        let Some(binding) = binding.filter(|b| b.is_active()) else {
            return self.reply_with_link_hint(&msg, &conv, &hooks, &registration).await;
        };

        // Update last_seen_at (best-effort).
        let _ = hooks.bindings.mark_seen(channel_type, user_id).await;

        // Route to the bound tenant's agent (replaces the M0 per-channel
        // chat_id gate).
        let target_tenant = TenantContext::new(TenantId::new(&binding.org_id).map_err(|e| {
            anyhow::anyhow!(
                "invalid org_id in binding row {} (channel={}, platform_user={}): {e}",
                binding.id,
                binding.channel_type,
                binding.platform_user_id,
            )
        })?);
        self.dispatch_to_handler(msg, conv, registration, target_tenant).await
    }

    /// Reply with the "go bind your account" hint without dispatching
    /// anywhere.  The reply is persisted under the dispatcher's default
    /// tenant (platform rows have no tenant scope).
    async fn reply_with_link_hint(
        &self,
        msg: &InboundMessage,
        conv: &ConversationContext,
        _hooks: &PlatformBotHooks,
        _registration: &ChannelRegistration,
    ) -> anyhow::Result<()> {
        let reply = HandlerReply {
            content: TELEGRAM_LINK_HINT_TEMPLATE.to_string(),
            title: None,
            urgency: Urgency::Normal,
        };
        // Persist under self.tenant (defaults to tenant zero in single-
        // user setups); the platform bot has no tenant scope of its own.
        let store = ChannelMessageStore::new(self.db.pool(), &self.tenant);
        // No session for unbound users — we explicitly do not dispatch
        // to a handler.  Skip the inbound insert (no tenant to attach
        // it to) and just send the hint.
        self.route_reply(msg, conv, reply, "platform-unbound", &store).await
    }

    /// `/start <token>` carve-out: verify the token, create or refresh
    /// the binding, and reply with a success confirmation.  Invalid or
    /// replayed tokens get a friendly error reply but **no** binding.
    async fn handle_start_command(
        &self,
        token: &str,
        msg: &InboundMessage,
        conv: &ConversationContext,
        hooks: &PlatformBotHooks,
        _registration: &ChannelRegistration,
    ) -> anyhow::Result<()> {
        // M5: verify the token's `bot_channel_id` claim matches the
        // current dispatcher's row id BEFORE consuming.  Mismatched
        // tokens are not "used" (their `jti` is not marked seen) so a
        // user who taps the wrong deep link can still redeem the link
        // through the right bot.
        //
        // verify() is non-consuming (no jti mark); consume() is
        // consuming.  Split the flow so the scope check happens before
        // consumption.
        let pre_claims = match hooks.start_token_signer.verify(token) {
            Ok(c) => c,
            Err(err) => {
                let text = match err {
                    StartTokenError::Invalid(m) if m.to_lowercase().contains("exp") => {
                        "This onboarding link has expired. Mint a fresh one from the app's Settings → Connect Telegram page.".to_string()
                    }
                    StartTokenError::Invalid(m) => {
                        format!("This onboarding link is invalid: {m}")
                    }
                    other => format!("Couldn't activate this link: {other}"),
                };
                let reply = HandlerReply {
                    content: text,
                    title: None,
                    urgency: Urgency::Normal,
                };
                let store = ChannelMessageStore::new(self.db.pool(), &self.tenant);
                return self.route_reply(msg, conv, reply, "platform-start-error", &store).await;
            }
        };
        if !self.start_token_scope_matches(&pre_claims) {
            let reply = HandlerReply {
                content: "This onboarding link was minted for a different bot. \
                     Open it through the bot whose Settings → Connect Telegram page produced it."
                    .to_string(),
                title: None,
                urgency: Urgency::Normal,
            };
            let store = ChannelMessageStore::new(self.db.pool(), &self.tenant);
            return self.route_reply(msg, conv, reply, "branded-start-wrong-bot", &store).await;
        }
        let claims = match hooks.start_token_signer.consume(
            token,
            CHAT_USER_BIND_SCOPE,
            hooks.start_token_seen.as_ref(),
        ) {
            Ok(claims) => claims,
            Err(err) => {
                let text = match err {
                    StartTokenError::Replayed => {
                        "This onboarding link has already been used. Mint a fresh one from the app's Settings → Connect Telegram page.".to_string()
                    }
                    StartTokenError::Invalid(m) if m.to_lowercase().contains("exp") => {
                        "This onboarding link has expired. Mint a fresh one from the app's Settings → Connect Telegram page.".to_string()
                    }
                    StartTokenError::Invalid(m) => {
                        format!("This onboarding link is invalid: {m}")
                    }
                    other => format!("Couldn't activate this link: {other}"),
                };
                let reply = HandlerReply {
                    content: text,
                    title: None,
                    urgency: Urgency::Normal,
                };
                let store = ChannelMessageStore::new(self.db.pool(), &self.tenant);
                return self.route_reply(msg, conv, reply, "platform-start-error", &store).await;
            }
        };

        // Persist the binding.
        let user_id = msg
            .platform_user_id
            .as_deref()
            .ok_or_else(|| anyhow::anyhow!("/start without platform_user_id"))?;
        let chat_id = &conv.conversation_id;
        let channel_type = msg.channel_type.as_str();
        hooks
            .bindings
            .upsert(
                channel_type,
                user_id,
                chat_id,
                &claims.org_id,
                &claims.ah_user_id,
            )
            .await
            .map_err(|e| anyhow::anyhow!("binding upsert: {e}"))?;

        let reply = HandlerReply {
            content: "You're connected. Send a message any time and I'll forward it to your Agent Harbor agent.".to_string(),
            title: None,
            urgency: Urgency::Normal,
        };
        let store = ChannelMessageStore::new(self.db.pool(), &self.tenant);
        self.route_reply(msg, conv, reply, "platform-start-ok", &store).await
    }

    /// M7 Slice 1+2: group-chat dispatch path.
    ///
    /// Looks up the room in `chat_room_bindings`:
    /// - When found and active, BUFFERS the inbound to
    ///   `channel_messages` first (so the agent's invoke path always
    ///   sees the full turn-cluster), then consults the
    ///   `AttentionClassifier`:
    ///   * `Attention::Buffer` → stop (DB write done; no agent dispatch).
    ///   * `Attention::Invoke` → dispatch to the bound workspace's agent
    ///     (the agent reads the recent un-addressed messages from
    ///     `channel_messages` as context).
    /// - When not found, checks for `/connect <token>` (Flow A) which
    ///   creates the binding, or `/connect` no-token (Flow B picker, M7
    ///   Slice 2).  A pure-numeric reply (`"1"`, `"2"`, …) consumes any
    ///   pending picker the same user opened.  Any other content in an
    ///   unbound room is buffered to `channel_messages` (Slice 2).
    async fn handle_group_inbound(
        &self,
        msg: InboundMessage,
        conv: ConversationContext,
        hooks: PlatformBotHooks,
        registration: ChannelRegistration,
    ) -> anyhow::Result<()> {
        let Some(room_store) = hooks.room_bindings.clone() else {
            // No room-binding store wired up — the dispatcher cannot
            // route group inbound, so silently drop.  Operator
            // misconfiguration; surfaces in logs.
            warn!(
                channel = %msg.channel_type,
                "group inbound but no ChatRoomBindingStore configured; dropping"
            );
            return Ok(());
        };

        let channel_type = msg.channel_type.as_str();
        let platform_chat_id = conv.conversation_id.as_str();

        let existing = room_store
            .get_active(channel_type, platform_chat_id)
            .await
            .map_err(|e| anyhow::anyhow!("room binding lookup: {e}"))?
            .filter(|b| b.is_active());

        if let Some(binding) = existing {
            // Bound room: buffer + classify + (maybe) dispatch.
            let target_tenant =
                TenantContext::new(TenantId::new(&binding.org_id).map_err(|e| {
                    anyhow::anyhow!(
                        "invalid org_id in room binding row {} (channel={}, chat={}): {e}",
                        binding.id,
                        binding.channel_type,
                        binding.platform_chat_id,
                    )
                })?);

            // Always persist the inbound row first so the agent's
            // invoke path can read the recent un-addressed messages.
            // We do this BEFORE the classifier so the `Buffer` branch
            // still records the message.
            let store = ChannelMessageStore::new(self.db.pool(), &target_tenant);
            let session_id = self
                .resolve_session_id(&store, &msg.channel_type, &conv.conversation_id)
                .await?;
            let inbound_message_id = store
                .insert(&ChannelMessageRecord {
                    id: 0,
                    channel_type: msg.channel_type.clone(),
                    conversation_id: conv.conversation_id.clone(),
                    external_message_id: conv.thread_id.clone(),
                    timestamp: msg.timestamp as i64,
                    direction: ChannelMessageDirection::Inbound,
                    sender: msg.sender.clone(),
                    content: msg.content.clone(),
                    session_id: Some(session_id.clone()),
                    created_at: String::new(),
                })
                .await?;

            // Classify.  When no classifier is wired up (Slice 1 back-
            // compat), fall back to "always invoke" so existing tests
            // (`room_token_flow_a_round_trip`) keep working.
            let attention = match hooks.attention.as_ref() {
                Some(c) => c.classify(&msg),
                None => crate::group_attention::Attention::Invoke,
            };
            if matches!(attention, crate::group_attention::Attention::Buffer) {
                debug!(
                    channel = %msg.channel_type,
                    chat = %conv.conversation_id,
                    "group inbound classified as Buffer; persisted but not dispatched"
                );
                return Ok(());
            }

            // M7 Slice 3: RBAC gate.  When a policy + roles lookup are
            // wired up, consult them now (after Invoke classification,
            // before agent dispatch).  Deny replies politely so the
            // refusal is auditable (no silent ignore).  When the policy
            // is not wired up (Slice 1/2 back-compat or pre-Slice 3
            // tests), fall through to the agent — equivalent to the
            // spec's default policy (`Allow("operator")`).
            let mut rbac_decision = crate::chat_rbac::RbacDecision::Allow("operator".to_string());
            if let (Some(policy), Some(platform_user_id)) =
                (hooks.rbac_policy.as_ref(), msg.platform_user_id.as_deref())
            {
                let empty_lookup: Arc<dyn crate::chat_rbac::PlatformRolesLookup> =
                    Arc::new(EmptyRolesLookup);
                let roles_lookup: &dyn crate::chat_rbac::PlatformRolesLookup =
                    hooks.roles_lookup.as_deref().unwrap_or(empty_lookup.as_ref());
                let decision = policy
                    .decide(
                        &binding.org_id,
                        &binding.workspace_id,
                        &msg.channel_type,
                        platform_user_id,
                        &conv.conversation_id,
                        roles_lookup,
                    )
                    .await;
                if matches!(decision, crate::chat_rbac::RbacDecision::Deny) {
                    debug!(
                        channel = %msg.channel_type,
                        chat = %conv.conversation_id,
                        platform_user_id,
                        "group inbound denied by RBAC policy"
                    );
                    let reply = HandlerReply {
                        content: "You are not authorized to invoke the agent in this room."
                            .to_string(),
                        title: None,
                        urgency: Urgency::Normal,
                    };
                    return self.route_reply(&msg, &conv, reply, &session_id, &store).await;
                }
                rbac_decision = decision;
            }

            // Multi-Participant M2 (deliverable 3): resolve the inbound sender to
            // a ChannelParticipant whose trust follows the RBAC decision (bound
            // admin → Trusted, everyone else → Untrusted).
            let sender = crate::chat_rbac::channel_participant_from_inbound(&msg, &rbac_decision);

            // Multi-Participant M2 (deliverable 4): render the recent buffered,
            // un-addressed group messages (everything in this session before the
            // current invoking message) as a run of per-sender attributed lines,
            // so the invoked handler can hand the agent the ambient turn-cluster
            // as attributed context rather than an anonymous block.
            let ambient_buffer = self
                .assemble_ambient_buffer(
                    &store,
                    &msg.channel_type,
                    &conv.conversation_id,
                    msg.timestamp,
                )
                .await?;

            // Invoke path: hand off to the agent handler.  The handler
            // sees the message as-is, plus the resolved sender identity
            // and the attributed ambient buffer on the HandlerContext.
            self.delivery_scope.add(target_tenant.org_id().as_str());
            let ctx = HandlerContext {
                session_id: session_id.clone(),
                registration: registration.clone(),
                tenant: target_tenant.clone(),
                sender: Some(sender),
                ambient_buffer,
                inbound_message_id: Some(inbound_message_id),
            };
            let reply = match self.handler.handle(&msg, &ctx).await {
                Ok(Some(reply)) => reply,
                Ok(None) => return Ok(()),
                Err(e) => return Err(e),
            };
            if reply.content.is_empty() {
                return Ok(());
            }
            return self.route_reply(&msg, &conv, reply, &session_id, &store).await;
        }

        // Unbound room.
        //
        // Order matters here.  Picker selections (`/connect <N>` or a
        // pure-numeric reply) MUST be tested BEFORE Flow A's
        // `/connect <token>` because a small integer "1" is a valid
        // `parse_connect_command` result and we don't want to attempt
        // a JWT decode on it.
        if let Some(n) = parse_picker_number(&msg.content) {
            return self.handle_flow_b_select_picker(n, &msg, &conv, &hooks, &room_store).await;
        }
        if is_bare_connect_command(&msg.content) {
            return self.handle_flow_b_open_picker(&msg, &conv, &hooks, &room_store).await;
        }
        if let Some(token) = parse_connect_command(&msg.content) {
            // `/connect <token>` (Flow A) — Slice 1 path.
            return self.handle_connect_command(token, &msg, &conv, &hooks, &room_store).await;
        }

        // Buffer the message under the dispatcher's default tenant so
        // we still preserve channel history in case a binding is set
        // up later.  Use `self.tenant` (typically the platform-bot's
        // default tenant) since the room has no bound workspace yet.
        let store = ChannelMessageStore::new(self.db.pool(), &self.tenant);
        let session_id = self
            .resolve_session_id(&store, &msg.channel_type, &conv.conversation_id)
            .await?;
        store
            .insert(&ChannelMessageRecord {
                id: 0,
                channel_type: msg.channel_type.clone(),
                conversation_id: conv.conversation_id.clone(),
                external_message_id: conv.thread_id.clone(),
                timestamp: msg.timestamp as i64,
                direction: ChannelMessageDirection::Inbound,
                sender: msg.sender.clone(),
                content: msg.content.clone(),
                session_id: Some(session_id),
                created_at: String::new(),
            })
            .await?;
        Ok(())
    }

    /// M7 Slice 2 Flow B: `/connect` (no token) opens an in-room
    /// picker so the running user can bind the room to one of their
    /// reachable workspaces.
    async fn handle_flow_b_open_picker(
        &self,
        msg: &InboundMessage,
        conv: &ConversationContext,
        hooks: &PlatformBotHooks,
        _room_store: &Arc<ChatRoomBindingStore>,
    ) -> anyhow::Result<()> {
        let store = ChannelMessageStore::new(self.db.pool(), &self.tenant);
        let Some(user_id) = msg.platform_user_id.as_deref() else {
            return Ok(());
        };
        let channel_type = msg.channel_type.as_str();

        // Look up the user's identity via chat_user_bindings.  Without
        // an active binding, the user has no identity to act with —
        // reply with the polite hint and stop.
        let binding = hooks
            .bindings
            .get_active(channel_type, user_id)
            .await
            .map_err(|e| anyhow::anyhow!("binding store lookup: {e}"))?
            .filter(|b| b.is_active());
        let Some(binding) = binding else {
            let reply = HandlerReply {
                content: "You need to connect your account privately first. \
                          DM me and run /start <token> from the app's Settings → Connect Telegram \
                          to bind, then run /connect here again."
                    .to_string(),
                title: None,
                urgency: Urgency::Normal,
            };
            return self.route_reply(msg, conv, reply, "room-flow-b-unbound", &store).await;
        };

        // List the workspaces this user can pick.
        let lookup: Arc<dyn WorkspaceListLookup> = hooks
            .workspace_list
            .clone()
            .unwrap_or_else(|| Arc::new(EmptyWorkspaceList) as Arc<dyn WorkspaceListLookup>);
        let choices = lookup
            .list_workspaces(&binding.ah_user_id, channel_type, user_id)
            .await
            .map_err(|e| anyhow::anyhow!("workspace list lookup: {e}"))?;

        if choices.is_empty() {
            let reply = HandlerReply {
                content: "No workspaces available to bind this room to. \
                          Ask a workspace admin to mint a room-token from the app's \
                          Chat rooms settings and run /connect <token> here."
                    .to_string(),
                title: None,
                urgency: Urgency::Normal,
            };
            return self.route_reply(msg, conv, reply, "room-flow-b-empty", &store).await;
        }

        // Render the picker text and stash the pending picker.
        let mut lines = Vec::with_capacity(choices.len() + 1);
        lines.push("Pick a workspace to bind this room to:".to_string());
        for (i, choice) in choices.iter().enumerate() {
            lines.push(format!("{}) {}", i + 1, choice.display_name));
        }
        lines.push(
            "Reply with the number (e.g. \"1\") or send /connect <N> within 5 minutes.".to_string(),
        );
        let text = lines.join("\n");

        let Some(picker) = hooks.picker_state.as_ref().cloned() else {
            // Misconfiguration: workspace_list present but no picker
            // state to remember the user's pending choice.  Bail with
            // a diagnostic.
            let reply = HandlerReply {
                content: "Picker state is not configured. Please contact your admin.".to_string(),
                title: None,
                urgency: Urgency::Normal,
            };
            return self.route_reply(msg, conv, reply, "room-flow-b-no-state", &store).await;
        };
        picker.insert(
            channel_type,
            &conv.conversation_id,
            user_id,
            &binding.ah_user_id,
            &binding.org_id,
            choices,
        );

        let reply = HandlerReply {
            content: text,
            title: None,
            urgency: Urgency::Normal,
        };
        self.route_reply(msg, conv, reply, "room-flow-b-picker", &store).await
    }

    /// M7 Slice 2 Flow B: handle a numeric reply that selects one of
    /// the pending picker's choices.  Validates the running user has
    /// access to the picked workspace BEFORE inserting the binding
    /// (defense-in-depth against access revoked between picker render
    /// and selection).
    async fn handle_flow_b_select_picker(
        &self,
        n: usize,
        msg: &InboundMessage,
        conv: &ConversationContext,
        hooks: &PlatformBotHooks,
        room_store: &Arc<ChatRoomBindingStore>,
    ) -> anyhow::Result<()> {
        let store = ChannelMessageStore::new(self.db.pool(), &self.tenant);
        let Some(user_id) = msg.platform_user_id.as_deref() else {
            return Ok(());
        };
        let channel_type = msg.channel_type.as_str();

        let Some(picker) = hooks.picker_state.as_ref().cloned() else {
            // No picker state: numeric replies are not picker
            // selections.  Silently buffer.
            return self.buffer_inbound_no_binding(msg, conv, &store).await;
        };
        let Some(pick) = picker.consume(channel_type, &conv.conversation_id, user_id, n) else {
            // Either no pending picker or n is out of range; buffer.
            return self.buffer_inbound_no_binding(msg, conv, &store).await;
        };

        // Re-verify workspace access at consume time.  Mirrors the
        // Flow A authorization invariant.
        let access_checker: Arc<dyn WorkspaceAccessCheck> = hooks
            .workspace_access
            .clone()
            .unwrap_or_else(|| Arc::new(AllowAllAccess) as Arc<dyn WorkspaceAccessCheck>);
        let allowed = access_checker
            .has_access(&pick.org_id, &pick.choice.workspace_id, &pick.ah_user_id)
            .await
            .map_err(|e| anyhow::anyhow!("workspace access check: {e}"))?;
        if !allowed {
            let reply = HandlerReply {
                content: format!(
                    "You no longer have access to workspace `{}`. \
                     Ask a workspace admin to restore your access and try again.",
                    pick.choice.workspace_id
                ),
                title: None,
                urgency: Urgency::Normal,
            };
            return self.route_reply(msg, conv, reply, "room-flow-b-revoked", &store).await;
        }

        room_store
            .upsert(
                channel_type,
                &conv.conversation_id,
                &pick.org_id,
                &pick.choice.workspace_id,
                &pick.ah_user_id,
            )
            .await
            .map_err(|e| anyhow::anyhow!("room binding upsert: {e}"))?;

        let reply = HandlerReply {
            content: format!("Connected to workspace `{}`.", pick.choice.workspace_id),
            title: None,
            urgency: Urgency::Normal,
        };
        self.route_reply(msg, conv, reply, "room-flow-b-ok", &store).await
    }

    /// Persist `msg` to `channel_messages` under the dispatcher's
    /// default tenant (used when the room has no binding and we don't
    /// have a workspace tenant to attribute the message to).
    async fn buffer_inbound_no_binding(
        &self,
        msg: &InboundMessage,
        conv: &ConversationContext,
        store: &ChannelMessageStore<'_>,
    ) -> anyhow::Result<()> {
        let session_id =
            self.resolve_session_id(store, &msg.channel_type, &conv.conversation_id).await?;
        store
            .insert(&ChannelMessageRecord {
                id: 0,
                channel_type: msg.channel_type.clone(),
                conversation_id: conv.conversation_id.clone(),
                external_message_id: conv.thread_id.clone(),
                timestamp: msg.timestamp as i64,
                direction: ChannelMessageDirection::Inbound,
                sender: msg.sender.clone(),
                content: msg.content.clone(),
                session_id: Some(session_id),
                created_at: String::new(),
            })
            .await?;
        Ok(())
    }

    /// M7 Slice 1: `/connect <token>` (Flow A) — validate the JWT, re-
    /// check that `claims.ah_user_id` still has access to
    /// `claims.workspace_id`, and insert a `chat_room_bindings` row.
    ///
    /// On access-revoked (the authorization invariant), the JTI is NOT
    /// marked seen — the user can retry once access is restored.  See
    /// `External-Conversation-Routing.md` §"Authorization invariant".
    async fn handle_connect_command(
        &self,
        token: &str,
        msg: &InboundMessage,
        conv: &ConversationContext,
        hooks: &PlatformBotHooks,
        room_store: &Arc<ChatRoomBindingStore>,
    ) -> anyhow::Result<()> {
        let store = ChannelMessageStore::new(self.db.pool(), &self.tenant);

        // Verify (non-consuming) so the access check happens BEFORE the
        // JTI is marked seen.  Bad signature / expired / scope-mismatch
        // tokens get a friendly error reply.
        let pre_claims = match hooks.start_token_signer.verify(token) {
            Ok(c) => c,
            Err(err) => {
                let text = match err {
                    StartTokenError::Invalid(m) if m.to_lowercase().contains("exp") => {
                        "This connect link has expired. Mint a fresh one from the workspace's Chat rooms settings.".to_string()
                    }
                    StartTokenError::Invalid(m) => {
                        format!("This connect link is invalid: {m}")
                    }
                    other => format!("Couldn't activate this link: {other}"),
                };
                let reply = HandlerReply {
                    content: text,
                    title: None,
                    urgency: Urgency::Normal,
                };
                return self.route_reply(msg, conv, reply, "room-connect-error", &store).await;
            }
        };

        // Enforce the room-bind scope + workspace_id presence invariant
        // at the claims layer.  We can't call `consume(scope=...)` yet
        // because we want to defer the JTI mark to AFTER the access
        // check.
        let workspace_id = match pre_claims.require_room_bind() {
            Ok(ws) => ws.to_string(),
            Err(err) => {
                let text = match err {
                    StartTokenError::ScopeMismatch { .. } => {
                        "This link isn't a room-connect token. Mint a fresh one from the workspace's Chat rooms settings.".to_string()
                    }
                    other => format!("Couldn't activate this link: {other}"),
                };
                let reply = HandlerReply {
                    content: text,
                    title: None,
                    urgency: Urgency::Normal,
                };
                return self.route_reply(msg, conv, reply, "room-connect-error", &store).await;
            }
        };

        // Authorization invariant: re-check that the user named in the
        // JWT still has access to the named workspace.  If not, refuse
        // the binding and (critically) do NOT mark the JTI seen — the
        // user can retry once their access is restored before the token
        // expires.
        let access_checker: Arc<dyn WorkspaceAccessCheck> = hooks
            .workspace_access
            .clone()
            .unwrap_or_else(|| Arc::new(AllowAllAccess) as Arc<dyn WorkspaceAccessCheck>);
        let allowed = access_checker
            .has_access(&pre_claims.org_id, &workspace_id, &pre_claims.ah_user_id)
            .await
            .map_err(|e| anyhow::anyhow!("workspace access check: {e}"))?;
        if !allowed {
            let reply = HandlerReply {
                content: format!(
                    "You no longer have access to workspace `{workspace_id}`. \
                     Ask a workspace admin to restore your access and try again."
                ),
                title: None,
                urgency: Urgency::Normal,
            };
            return self.route_reply(msg, conv, reply, "room-connect-access-revoked", &store).await;
        }

        // Consume the token (this is where the JTI gets marked seen).
        // The scope check inside `consume` is a defense-in-depth match
        // against `require_room_bind` above.
        let claims = match hooks.start_token_signer.consume(
            token,
            CHAT_ROOM_BIND_SCOPE,
            hooks.start_token_seen.as_ref(),
        ) {
            Ok(c) => c,
            Err(err) => {
                let text = match err {
                    StartTokenError::Replayed => {
                        "This connect link has already been used. Mint a fresh one from the workspace's Chat rooms settings.".to_string()
                    }
                    StartTokenError::Invalid(m) if m.to_lowercase().contains("exp") => {
                        "This connect link has expired. Mint a fresh one from the workspace's Chat rooms settings.".to_string()
                    }
                    StartTokenError::Invalid(m) => {
                        format!("This connect link is invalid: {m}")
                    }
                    other => format!("Couldn't activate this link: {other}"),
                };
                let reply = HandlerReply {
                    content: text,
                    title: None,
                    urgency: Urgency::Normal,
                };
                return self.route_reply(msg, conv, reply, "room-connect-error", &store).await;
            }
        };

        // Persist the binding.
        let channel_type = msg.channel_type.as_str();
        let platform_chat_id = conv.conversation_id.as_str();
        room_store
            .upsert(
                channel_type,
                platform_chat_id,
                &claims.org_id,
                &workspace_id,
                &claims.ah_user_id,
            )
            .await
            .map_err(|e| anyhow::anyhow!("room binding upsert: {e}"))?;

        let reply = HandlerReply {
            content: format!("Connected to workspace `{workspace_id}`."),
            title: None,
            urgency: Urgency::Normal,
        };
        self.route_reply(msg, conv, reply, "room-connect-ok", &store).await
    }

    /// Look up the channel registration that matches this inbound message.
    ///
    /// Authorization gate: the inbound `conversation_id` must equal the
    /// `chat_id` recorded at registration time.  This prevents any third
    /// party who discovers the bot from triggering the dispatcher.
    fn matching_registration(
        &self,
        msg: &InboundMessage,
        conv: &ConversationContext,
    ) -> Option<ChannelRegistration> {
        let reg = self.registry.channels.get(&msg.channel_type)?;
        let expected_chat = reg.config.get("chat_id")?;
        if expected_chat != &conv.conversation_id {
            return None;
        }
        Some(reg.clone())
    }

    /// Resolve which session id to attach this message to.
    ///
    /// If the most recent message for the conversation is within
    /// `idle_window`, reuse its session id.  Otherwise mint a new one.
    async fn resolve_session_id(
        &self,
        store: &ChannelMessageStore<'_>,
        channel: &str,
        conversation_id: &str,
    ) -> anyhow::Result<String> {
        let now = chrono::Utc::now().timestamp();
        let window_secs = self.idle_window.as_secs() as i64;

        let latest = store.latest_for(channel, conversation_id).await?;
        match latest {
            Some(prev) if (now - prev.timestamp) <= window_secs => {
                if let Some(sid) = prev.session_id {
                    return Ok(sid);
                }
            }
            _ => {}
        }

        // Either no history, the gap exceeds the idle window, or the prior
        // row has no session id (legacy data).  Mint a fresh session id and
        // backfill: existing rows in this conversation keep their old
        // session_id, but any future messages within the new window will
        // glue onto this one.
        Ok(format!("chat-{}", uuid::Uuid::new_v4()))
    }
}

/// Aborts a spawned task when dropped, so a helper task never outlives the
/// loop it serves.
pub struct AbortOnDrop(pub tokio::task::JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Posts conversation replies through a dispatcher's [`ChannelRouter`] and
/// records each as the conversation's outbound `channel_messages` row, whose
/// id is the delivery receipt. The reply threads off the inbound message it
/// answers (`ConversationContext.thread_id`), as a synchronous reply does.
struct RouterReplySink {
    db: Arc<Database>,
    router: Arc<ChannelRouter>,
}

#[async_trait::async_trait]
impl crate::conversation_dispatch::ReplySink for RouterReplySink {
    async fn deliver(
        &self,
        tenant: &TenantContext,
        dispatch: &ah_local_db::StoredDispatch,
        reply: &str,
    ) -> anyhow::Result<Option<i64>> {
        let thread_id = dispatch.message_key.strip_prefix("msg:").map(str::to_string);
        let outbound = ChannelMessage {
            id: MessageId::new(),
            content: reply.to_string(),
            urgency: Urgency::Normal,
            title: None,
            category: Some("chat_reply".to_string()),
            conversation: Some(ConversationContext {
                conversation_id: dispatch.conversation_id.clone(),
                thread_id,
                channel_type: dispatch.channel_type.clone(),
                reply_to: None,
                chat_kind: None,
            }),
        };
        // Sent first: a reply the network refused is not recorded, and the
        // dispatch stays undelivered for the next pass.
        self.router
            .route_to_channel(&dispatch.channel_type, &outbound)
            .map_err(|error| anyhow::anyhow!("route the reply: {error}"))?;
        let store = ChannelMessageStore::new(self.db.pool(), tenant);
        let receipt = store
            .insert(&ChannelMessageRecord {
                id: 0,
                channel_type: dispatch.channel_type.clone(),
                conversation_id: dispatch.conversation_id.clone(),
                external_message_id: None,
                timestamp: chrono::Utc::now().timestamp(),
                direction: ChannelMessageDirection::Outbound,
                sender: "agent".to_string(),
                content: reply.to_string(),
                session_id: None,
                created_at: String::new(),
            })
            .await?;
        Ok(Some(receipt))
    }
}

/// Build a [`ChannelInboundDispatcher`] from an [`AppState`]-like set of
/// dependencies.  Returns `None` when there are no channel registrations
/// (no point starting the dispatcher).
pub fn dispatcher_from_state(
    db: Arc<Database>,
    router: Arc<ChannelRouter>,
    registry: ChannelRegistry,
    tenant: TenantContext,
    handler: Arc<dyn MessageHandler>,
) -> Option<ChannelInboundDispatcher> {
    if registry.channels.is_empty() {
        return None;
    }
    Some(ChannelInboundDispatcher::new(
        db, router, registry, tenant, handler,
    ))
}

/// Test helper exposed for unit-test convenience: a `MessageHandler` whose
/// behaviour is driven by a script of pre-canned replies.
pub mod test_handler {
    use super::*;
    use std::sync::Mutex;
    use tokio::sync::mpsc as tokio_mpsc;

    /// Records every inbound message it sees and replies with the next
    /// pre-queued [`HandlerReply`].
    pub struct ScriptedHandler {
        replies: Mutex<std::collections::VecDeque<Option<HandlerReply>>>,
        seen_tx: tokio_mpsc::UnboundedSender<(InboundMessage, HandlerContext)>,
    }

    impl ScriptedHandler {
        pub fn new(
            replies: impl IntoIterator<Item = Option<HandlerReply>>,
        ) -> (
            Arc<Self>,
            tokio_mpsc::UnboundedReceiver<(InboundMessage, HandlerContext)>,
        ) {
            let (tx, rx) = tokio_mpsc::unbounded_channel();
            let handler = Arc::new(Self {
                replies: Mutex::new(replies.into_iter().collect()),
                seen_tx: tx,
            });
            (handler, rx)
        }
    }

    #[async_trait::async_trait]
    impl MessageHandler for ScriptedHandler {
        async fn handle(
            &self,
            message: &InboundMessage,
            ctx: &HandlerContext,
        ) -> anyhow::Result<Option<HandlerReply>> {
            let _ = self.seen_tx.send((message.clone(), ctx.clone()));
            Ok(self.replies.lock().unwrap().pop_front().flatten())
        }
    }

    /// Drain-and-collect helper: wait briefly for the dispatcher to put one
    /// item on `rx`, returning `None` on timeout.
    pub async fn next_seen(
        rx: &mut tokio_mpsc::UnboundedReceiver<(InboundMessage, HandlerContext)>,
        timeout: Duration,
    ) -> Option<(InboundMessage, HandlerContext)> {
        tokio::time::timeout(timeout, rx.recv()).await.ok().flatten()
    }
}
