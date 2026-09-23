---
title: Communication Channels
status: Draft
last_updated: 2026-06-07
---

# Communication Channels

## Summary

Communication Channels provides a unified abstraction for all interactions between Agent Harbor and its users. Rather than hard-coding communication into specific UIs, the system defines a `CommunicationChannel` trait that decouples message routing from delivery. This enables the [Manager Agent](Manager-Agent.md) to send notifications, request feedback, and deliver reports through whichever channel the user prefers — CLI, WebUI, Slack, email, or [voice](Voice-Channel.md).

> **See also:** [Notification Routing](Notification-Routing.md) extends
> this trait with a persistent inbox, typed response/ack state machine,
> DB-backed and REST-managed configuration, presence-aware sink
> resolution, per-delegated-agent override scopes, and a pluggable
> `Sink` registry that lets non-channel delivery targets (WebUI inbox,
> webhook, MQTT, push, SMS) participate alongside `CommunicationChannel`
> implementations. The `ChannelRouter` described in this document is the
> in-memory, TOML-configured routing engine that ships as the bootstrap
> default; when a tenant's Notification Routing DB tables hold rules,
> those rules take precedence and the TOML defaults are loaded into the
> registry only when DB rules are absent for the user.

## Goals

- Define a single abstract interface for all communication between agents and users.
- Support channel-specific capabilities (rich content, real-time interaction, attachments) without leaking them into the core abstraction.
- Enable user-configurable routing: different message types go to different channels based on urgency and user preference.
- Integrate cleanly with the existing Human Feedback mechanism from [Long-Horizon Task Execution](Long-Horizon-Task-Execution.md).
- Allow new channels to be added without modifying existing code.

## Non-Goals

- Agent-to-agent communication (that uses ACP and the REST API directly).
- Replacing the existing TUI or WebUI implementations. Those continue to work as they do today; this spec wraps them as channel implementations.
- Real-time streaming of agent stdout/stderr. That remains a session-level concern handled by the existing event system.

## Architecture

```
┌─────────────────────────────────────────────────────────────────┐
│  Manager Agent / Loop Driver                                     │
│                                                                   │
│  channel_router.send(message, urgency, preferences)              │
└────────────────────────┬────────────────────────────────────────┘
                         │
                ┌────────▼─────────┐
                │  Channel Router   │
                │  (routes by       │
                │   urgency +       │
                │   preference)     │
                └────────┬─────────┘
                         │
         ┌───────────────┼───────────────┬──────────────┐
         │               │               │              │
    ┌────▼────┐   ┌──────▼──────┐  ┌─────▼─────┐  ┌────▼────┐
    │  CLI    │   │   WebUI     │  │   Slack   │  │  Voice  │
    │ Channel │   │   Channel   │  │  Channel  │  │ Channel │
    └─────────┘   └─────────────┘  └───────────┘  └─────────┘
```

## Abstract `CommunicationChannel` Trait

```typescript
interface ChannelCapabilities {
  supports_rich_content: boolean; // HTML, markdown rendering
  supports_attachments: boolean; // files, images
  supports_realtime: boolean; // bidirectional, low-latency
  supports_threading: boolean; // message threads/replies
  max_message_length?: number; // character limit (null = unlimited)
  content_formats: ContentFormat[]; // "text" | "markdown" | "html"
}

interface Message {
  id: string;
  content: string;
  format: ContentFormat;
  urgency: 'low' | 'medium' | 'high' | 'critical';
  category: MessageCategory;
  task_id?: string;
  thread_id?: string;
  attachments?: Attachment[];
  metadata?: Record<string, string>;
}

type MessageCategory =
  | 'task_completion' // task finished successfully
  | 'task_failure' // task failed
  | 'feedback_request' // agent needs user input
  | 'progress_update' // periodic status
  | 'error_escalation' // something needs attention
  | 'heartbeat_report' // proactive check-in result
  | 'general'; // other

interface CommunicationChannel {
  /** Unique identifier for this channel type. */
  channel_id(): string;

  /** What this channel can do. */
  capabilities(): ChannelCapabilities;

  /** Send a message through this channel. */
  send(message: Message): Promise<SendResult>;

  /** Receive messages (for channels that support user-initiated input). */
  receive(options?: { timeout_ms?: number }): Promise<Message | null>;

  /** Subscribe to incoming messages (for real-time channels). */
  subscribe(callback: (message: Message) => void): Unsubscribe;

  /** Check if the channel is currently available/connected. */
  is_available(): Promise<boolean>;
}

type SendResult = { success: true; delivery_id: string } | { success: false; error: string };
type Unsubscribe = () => void;
```

## Built-in Channels

### CLI Channel

The existing terminal/TUI interface, wrapped as a `CommunicationChannel`.

| Capability   | Value                                       |
| ------------ | ------------------------------------------- |
| Rich content | Markdown (rendered via terminal formatting) |
| Attachments  | No (file paths only)                        |
| Real-time    | Yes (interactive TUI session)               |
| Threading    | No                                          |

**Behavior**: Messages appear in the TUI activity feed. Feedback requests create interactive prompts. When no TUI session is active, messages queue until the next `ah` CLI invocation.

### WebUI Channel

The existing web interface, wrapped as a `CommunicationChannel`.

| Capability   | Value                               |
| ------------ | ----------------------------------- |
| Rich content | HTML, Markdown                      |
| Attachments  | Yes (inline images, file downloads) |
| Real-time    | Yes (WebSocket)                     |
| Threading    | Yes (task-scoped threads)           |

**Behavior**: Messages appear in the WebUI notification panel and task activity feed. Supports rich formatting, inline diffs, and interactive feedback forms.

### REST API Channel

For programmatic integrations and custom UIs.

| Capability   | Value                   |
| ------------ | ----------------------- |
| Rich content | JSON-structured         |
| Attachments  | Yes (URLs)              |
| Real-time    | Via webhooks or polling |
| Threading    | Yes (via thread_id)     |

**Behavior**: Messages are delivered via webhook POST or queued for polling. Enables custom dashboards, mobile apps, and third-party integrations.

## Future Channels

### Slack Channel

```typescript
class SlackChannel implements CommunicationChannel {
  // Posts to a configured Slack channel or DM
  // Supports threading, rich blocks, and file attachments
  // Feedback requests become interactive Slack messages with buttons
}
```

### Email Channel

```typescript
class EmailChannel implements CommunicationChannel {
  // Sends email notifications for non-urgent, long-form content
  // Feedback requests include reply-by-email support
  // Best for: daily digests, completion reports, error escalations
}
```

### Voice Channel

See [Voice Channel](Voice-Channel.md) for the full specification. Voice is a `CommunicationChannel` implementation that supports real-time conversation and async voice memos.

### Channel Registration

Users register channels with their workspace's Manager Agent using the `ah manager join` command:

```bash
ah manager join slack --webhook-url <URL> --bot-token <TOKEN>
ah manager join telegram --bot-token <TOKEN>
ah manager join email --smtp-host <HOST> --from <ADDR> --to <ADDR>
```

Channel registration stores credentials in the workspace's `.ah/` directory. The Manager Agent uses registered channels for notifications, feedback requests, and heartbeat reports according to the configured routing preferences.

To manage channels:

```bash
ah manager channels         # list registered channels
ah manager leave <channel>  # unregister a channel
```

## Channel Router

The router decides which channel(s) to use for each message based on urgency, category, and user preferences.

### Routing Algorithm

```
1. Get user's notification preferences.
2. Find preference rules matching (category, urgency).
3. Filter to channels that are currently available.
4. If no specific rule matches, use urgency-based defaults:
   - critical  → all available channels
   - high      → primary channel + fallback
   - medium    → primary channel only
   - low       → queue for next session (no push notification)
5. Adapt message format to each channel's capabilities.
6. Send to all selected channels.
```

### Notification Preferences

> The TOML block below is the **bootstrap default**. When a user has
> any DB-backed routes in `notification_routes` for the active tenant,
> those routes win and this TOML is suppressed for that user. See
> [Notification Routing](Notification-Routing.md) § TOML Bootstrap
> Preferences for the migration semantics and the
> `POST /api/v1/notification-routes/import-toml` helper.

Users configure per-channel, per-category routing:

```toml
[communication.preferences]
primary_channel = "cli"
fallback_channel = "slack"

[communication.routing]
# category = "channel:urgency_threshold"
task_completion = "slack:low"
task_failure = "slack:low, email:medium"
feedback_request = "cli:low, slack:high"
progress_update = "webui:low"
error_escalation = "slack:low, email:low"
heartbeat_report = "cli:medium"

[communication.quiet_hours]
enabled = true
start = "22:00"
end = "08:00"
timezone = "Europe/Berlin"
override_for = ["critical"]   # critical messages bypass quiet hours
```

### Message Adaptation

The router adapts message content to channel capabilities:

```typescript
interface MessageAdapter {
  /** Convert a message to the format best suited for a channel. */
  adapt(message: Message, capabilities: ChannelCapabilities): Message;
}
```

For example:

- A completion report with HTML tables sent to CLI gets converted to ASCII table.
- A feedback request sent to Slack gets interactive buttons.
- A progress update sent to email gets formatted as a digest paragraph.

## Integration with Human Feedback

The [Long-Horizon Task Execution](Long-Horizon-Task-Execution.md) spec defines a Human Feedback mechanism where agents can request user input without blocking execution. Communication Channels extends this:

1. **Feedback requests** are `Message` objects with `category: "feedback_request"`.
2. The Channel Router delivers them to the user's preferred channel.
3. User responses arrive back through `receive()` or `subscribe()` on whichever channel they used.
4. The response is stored in the Feedback API (existing Agent Harbor REST endpoint).
5. The next agent session picks up the feedback.

This means a user could receive a feedback request on Slack, respond there, and the agent picks up the response — even though the agent runs in a terminal workspace.

> [Notification Routing](Notification-Routing.md) generalizes this:
> feedback requests become `NotificationKind::FeedbackRequest` and the
> legacy `/v1/feedback-*` REST endpoints delegate to the Notification
> Router. The mapping is documented in Notification Routing
> § Integration with Human Feedback; existing agents continue to use the
> legacy endpoints without modification.

## Configuration

```toml
[communication]
enabled = true
default_channel = "cli"

[communication.channels.cli]
enabled = true

[communication.channels.webui]
enabled = true

[communication.channels.slack]
enabled = false
webhook_url = ""
bot_token = ""
default_channel_id = ""

[communication.channels.email]
enabled = false
smtp_host = ""
smtp_port = 587
from_address = ""
to_address = ""

[communication.channels.voice]
enabled = false
# See Voice-Channel.md for voice-specific configuration
```

## Crate Architecture

Communication Channels are implemented as a module within `ah-core`. See [Repository Layout](Repository-Layout.md) for the full workspace map.

### Implementation in `ah-core`

The `CommunicationChannel` trait and `ChannelRouter` live in `ah-core` because they depend on Agent Harbor's task model, feedback system, and configuration infrastructure. Individual channel implementations may pull in external dependencies gated by cargo features.

```rust
// crates/ah-core/src/channels/mod.rs
pub mod cli;        // wraps existing TUI/CLI interaction
pub mod webui;      // wraps WebUI WebSocket notifications
pub mod rest;       // webhook-based channel
pub mod slack;      // feature = "slack"
pub mod email;      // feature = "email"
pub mod voice;      // delegates to ah-audio, feature = "voice"
```

The voice channel implementation in `ah-core` is a thin adapter that delegates audio processing to `ah-audio` (see [Voice Channel](Voice-Channel.md)). This keeps audio DSP dependencies out of `ah-core` unless the `voice` feature is enabled.

### CLI Integration (`ah-cli`)

```bash
# List configured channels and their status
ah channels list

# Test a channel
ah channels test slack --message "Hello from Agent Harbor"

# View notification preferences
ah channels preferences

# Send a manual notification
ah notify "Deployment complete" --channel slack --urgency high

# View message history
ah channels history --since "2 hours ago"
```

## Cross-References

- [Notification Routing](Notification-Routing.md) — DB-backed configuration, persistent inbox, typed responses, pluggable Sink registry, and presence-aware routing built on top of this trait
- [Manager Agent](Manager-Agent.md) — the primary sender of messages through channels
- [Voice Channel](Voice-Channel.md) — voice-specific `CommunicationChannel` implementation
- [Long-Horizon Task Execution](Long-Horizon-Task-Execution.md) — defines the Feedback mechanism that channels extend
- [External Conversation Routing](External-Conversation-Routing.md) — per-binding presence signal consumed by Notification Routing's `PresenceAware` sink
- [Agent Memory](Agent-Memory.md) — stores user communication preferences
- [Workspaces](Workspaces.md) — channels are registered per-workspace
- [Repository Layout](Repository-Layout.md) — crate placement within the workspace
