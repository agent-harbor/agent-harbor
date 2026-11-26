/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Shared types and interfaces for the chat service adapter system.
 * This module defines the common data structures used across all chat service adapters
 * for browser automation.
 *
 * @see ChatServiceAdapter.status.md for the full design specification
 */

/**
 * Features that may be supported by chat services.
 * Used for capability discovery and feature-gated operations.
 */
export enum ChatFeature {
  // === Response Modes ===
  /** Extended thinking/reasoning (Claude, Grok Think Mode) */
  ExtendedThinking = 'extended_thinking',
  /** Deep research with multi-step web search (Gemini, ChatGPT) */
  DeepResearch = 'deep_research',
  /** Agent mode for autonomous task execution (ChatGPT) */
  AgentMode = 'agent_mode',
  /** Web search integration */
  WebSearch = 'web_search',
  /** Code execution sandbox */
  CodeExecution = 'code_execution',

  // === Content Types ===
  /** Image generation (DALL-E, Grok Imagine) */
  ImageGeneration = 'image_generation',
  /** Video generation (Grok Imagine) */
  VideoGeneration = 'video_generation',
  /** File/document upload */
  FileUpload = 'file_upload',
  /** Voice input */
  VoiceInput = 'voice_input',
  /**
   * Full voice conversation in the web UI (ChatGPT voice mode, Gemini Live,
   * Grok voice). Never advertised statically: specs/Voice-Backend-System.md
   * requires a live capability probe against the user's profile, so adapters
   * report it only from `probeVoiceMode` (voice/web-voice-session.ts).
   */
  VoiceConversation = 'voice_conversation',
  /** The web UI shows the voice conversation's transcript in the DOM */
  VoiceTranscriptExtraction = 'voice_transcript_extraction',
  /** The reply audio the page plays can be captured (voice/audio-tap.ts) */
  BrowserAudioOutputCapture = 'browser_audio_output_capture',
  /** Audio files can be attached to a text-chat turn */
  AudioFileUpload = 'audio_file_upload',

  // === UI Features ===
  /** Artifacts panel (Claude) */
  Artifacts = 'artifacts',
  /** Canvas/collaborative editing (ChatGPT, Gemini) */
  Canvas = 'canvas',
  /** Model selection */
  ModelSelection = 'model_selection',

  // === Integrations ===
  /** MCP server connections (Claude) */
  McpIntegration = 'mcp_integration',
  /** External service connections (Google Workspace, etc.) */
  ExternalIntegrations = 'external_integrations',

  // === History ===
  /** Chat history sidebar */
  ChatHistory = 'chat_history',
  /** Chat export functionality */
  ChatExport = 'chat_export',
  /** Chat sharing/publishing */
  ChatSharing = 'chat_sharing',
}

/**
 * Information about a model available in a chat service.
 */
export interface ModelInfo {
  /** Unique identifier for the model (e.g., 'gpt-4o', 'claude-3-opus') */
  id: string;
  /** Human-readable display name */
  displayName: string;
  /** Optional description of the model's capabilities */
  description?: string;
  /** Features specific to this model */
  modelFeatures: Set<ChatFeature>;
  /** Whether this model requires a paid subscription tier */
  requiresPaid: boolean;
}

/**
 * Serializable version of ModelInfo for JSON transport.
 * Converts the Set<ChatFeature> to an array for JSON compatibility.
 */
export interface ModelInfoJson {
  id: string;
  displayName: string;
  description?: string;
  modelFeatures: ChatFeature[];
  requiresPaid: boolean;
}

/**
 * Convert ModelInfo to JSON-serializable format.
 */
export function modelInfoToJson(info: ModelInfo): ModelInfoJson {
  return {
    id: info.id,
    displayName: info.displayName,
    description: info.description,
    modelFeatures: Array.from(info.modelFeatures),
    requiresPaid: info.requiresPaid,
  };
}

/**
 * Convert ModelInfoJson back to ModelInfo.
 */
export function modelInfoFromJson(json: ModelInfoJson): ModelInfo {
  return {
    id: json.id,
    displayName: json.displayName,
    description: json.description,
    modelFeatures: new Set(json.modelFeatures),
    requiresPaid: json.requiresPaid,
  };
}

/**
 * Information about the user's subscription tier.
 */
export interface TierInfo {
  /** Name of the subscription tier (e.g., 'Free', 'Pro', 'Team') */
  tierName: string;
  /** Whether this is a paid tier */
  isPaid: boolean;
  /** Rate limits that apply to this tier */
  rateLimits?: RateLimits;
}

/**
 * Rate limiting information for a subscription tier.
 */
export interface RateLimits {
  /** Maximum messages allowed per hour */
  messagesPerHour?: number;
  /** Maximum messages allowed per day */
  messagesPerDay?: number;
  /** Budget for thinking tokens (Claude extended thinking) */
  thinkingBudget?: number;
}

/**
 * Per-model usage window returned by provider usage collectors.
 */
export interface UsageModelBreakdown {
  /** Provider-specific model identifier or display name */
  model: string;
  /** Messages consumed in this model/window, if exposed by the provider */
  messages_used?: number;
  /** Message limit for this model/window, if exposed by the provider */
  messages_limit?: number | null;
  /** Window length in seconds, if this model has its own window */
  window_seconds?: number;
  /** UTC ISO-8601 reset timestamp for this model/window, if exposed */
  window_reset_at?: string | null;
}

/**
 * Provider usage-limit telemetry from authenticated browser adapters.
 *
 * Field names intentionally use snake_case to match the Rust credentials schema
 * and the milestone contract.
 */
export interface UsageRecord {
  /** Total messages consumed in the active usage window */
  messages_used: number;
  /** Total message limit in the active usage window, or null when undisclosed */
  messages_limit: number | null;
  /** Active usage window length in seconds */
  window_seconds: number;
  /** UTC ISO-8601 reset timestamp, or null when undisclosed */
  window_reset_at: string | null;
  /** Optional provider/model-level breakdowns */
  model_breakdown: UsageModelBreakdown[];
  /** Provider identifier such as claude or gemini */
  provider?: string;
  /** Provider-reported subscription tier, if visible */
  tier?: string;
  /** UTC ISO-8601 observation time */
  observed_at: string;
  /** Extra provider-specific metadata that must not affect stable fields */
  metadata?: Record<string, unknown>;
}

/**
 * Return a plain JSON UsageRecord with stable field names.
 */
export function usageRecordToJson(record: UsageRecord): UsageRecord {
  return {
    messages_used: record.messages_used,
    messages_limit: record.messages_limit,
    window_seconds: record.window_seconds,
    window_reset_at: record.window_reset_at,
    model_breakdown: record.model_breakdown.map(entry => ({
      model: entry.model,
      messages_used: entry.messages_used,
      messages_limit: entry.messages_limit,
      window_seconds: entry.window_seconds,
      window_reset_at: entry.window_reset_at,
    })),
    provider: record.provider,
    tier: record.tier,
    observed_at: record.observed_at,
    metadata: record.metadata,
  };
}

/**
 * Capability discovery interface for chat services.
 * Provides methods to query what features a service supports.
 */
export interface ChatCapabilities {
  /** Service identifier (e.g., 'chatgpt', 'claude', 'gemini', 'grok') */
  readonly serviceId: string;

  /** Human-readable service name */
  readonly displayName: string;

  /** Primary URL for this service */
  readonly primaryUrl: string;

  /** Check if a specific feature is supported */
  supports(feature: ChatFeature): boolean;

  /** Get all supported features */
  supportedFeatures(): Set<ChatFeature>;

  /** Get available models (if ModelSelection is supported) */
  availableModels(): ModelInfo[];

  /** Get current subscription tier limitations */
  tierInfo(): TierInfo | null;
}

/**
 * Role of a message in a chat conversation.
 */
export enum MessageRole {
  /** Message from the user */
  User = 'user',
  /** Message from the AI assistant */
  Assistant = 'assistant',
  /** System message (instructions, context) */
  System = 'system',
}

/**
 * A single message in a chat conversation.
 */
export interface ChatMessage {
  /** Role of the message sender */
  role: MessageRole;
  /** Text content of the message */
  content: string;
  /** Message ID if available from the service */
  id?: string;
  /** Timestamp when the message was created */
  timestamp?: Date;
  /** Artifacts attached to this message (Claude) */
  artifacts?: ArtifactInfo[];
  /** Citations/sources when web search was used */
  citations?: Citation[];
}

/**
 * Serializable version of ChatMessage for JSON transport.
 */
export interface ChatMessageJson {
  role: MessageRole;
  content: string;
  id?: string;
  timestamp?: string;
  artifacts?: ArtifactInfo[];
  citations?: Citation[];
}

/**
 * Convert ChatMessage to JSON-serializable format.
 */
export function chatMessageToJson(msg: ChatMessage): ChatMessageJson {
  return {
    role: msg.role,
    content: msg.content,
    id: msg.id,
    timestamp: msg.timestamp?.toISOString(),
    artifacts: msg.artifacts,
    citations: msg.citations,
  };
}

/**
 * Convert ChatMessageJson back to ChatMessage.
 */
export function chatMessageFromJson(json: ChatMessageJson): ChatMessage {
  return {
    role: json.role,
    content: json.content,
    id: json.id,
    timestamp: json.timestamp ? new Date(json.timestamp) : undefined,
    artifacts: json.artifacts,
    citations: json.citations,
  };
}

/**
 * Options for submitting a prompt to a chat service.
 */
export interface SubmitOptions {
  /** Wait timeout in milliseconds (default: 120000) */
  timeout?: number;
  /** Enable web search for this prompt */
  webSearch?: boolean;
  /** Enable extended thinking */
  extendedThinking?: boolean;
  /** Thinking token budget (service-specific) */
  thinkingBudget?: number;
  /**
   * Reasoning / intelligence mode to select before submitting. Either an
   * `ah ask` thinking level (`instant` | `think` | `xthink` | `deep-think`) or a
   * literal service menu label. The adapter selects it explicitly on every
   * submit because ChatGPT persists the last-used mode across sessions.
   */
  mode?: string;
  /** Hint that this is a deep research query — use longer stability threshold */
  deepResearch?: boolean;
  /**
   * Files to attach to the message as real attachments, unchanged
   * (`ah ask --upload`). The adapter attaches every one, waits until each name
   * shows as an attachment, and only then types and sends the prompt; if one
   * does not show, the submit fails and nothing is sent. Adapters without an
   * upload path refuse a non-empty list.
   */
  attachments?: AttachmentSpec[];
  /** How long to wait for every attachment to show (default 120000 ms). */
  attachConfirmTimeoutMs?: number;
  /**
   * Called once, just before the message is sent, with what is being sent
   * (`ah ask -v` logs it). It is called before the send so that a submit that
   * then fails or times out still leaves a record of what the service got.
   */
  onDelivery?: (record: DeliveryRecord) => void;
}

/** A text as a delivery record describes it. */
export interface TextDigest {
  /** Length in Unicode code points. */
  chars: number;
  /** Lowercase hex SHA-256 of its UTF-8 encoding. */
  sha256: string;
}

/** What a submit put into the composer before sending it. */
export interface DeliveryRecord {
  /** The real attachments (`SubmitOptions.attachments`), as sent. */
  attachments: AttachedFileInfo[];
  /** The text typed as the message. */
  message: TextDigest;
  /**
   * Prompt text the adapter delivered as an attachment of its own instead of
   * typing it: `pasted` (ChatGPT turns a large paste into a "Pasted text"
   * attachment) or `review.md` (Gemini uploads it as a file of that name).
   * Absent when the whole prompt was typed.
   */
  body?: TextDigest & { as: 'pasted' | 'review.md' };
}

/** One file to attach (`SubmitOptions.attachments`). */
export interface AttachmentSpec {
  /** Absolute path of the file to read. */
  path: string;
  /** The file name the service shows. */
  name: string;
  /**
   * The size `ah ask` inspected. When given, the file is refused, before
   * anything is attached, if the bytes read now have another size.
   */
  bytes?: number;
  /** The lowercase hex SHA-256 `ah ask` inspected; checked like `bytes`. */
  sha256?: string;
}

/** One file an adapter attached, computed from the bytes it sent. */
export interface AttachedFileInfo {
  name: string;
  bytes: number;
  /** Lowercase hex SHA-256 of the bytes sent. */
  sha256: string;
}

/**
 * Response from a chat service after prompt submission.
 */
export interface ChatResponse {
  /** The text content of the response */
  content: string;
  /** Message ID if available */
  messageId?: string;
  /** Model that generated the response */
  model?: string;
  /** Token usage statistics if available */
  usage?: TokenUsage;
  /** Response duration in milliseconds */
  durationMs?: number;
  /** Artifacts generated in the response (Claude) */
  artifacts?: ArtifactInfo[];
  /** Citations/sources from web search */
  citations?: Citation[];
  /** Thinking content if extended thinking was enabled */
  thinkingContent?: string;
}

/**
 * Token usage statistics for a response.
 */
export interface TokenUsage {
  /** Number of tokens in the input/prompt */
  inputTokens?: number;
  /** Number of tokens in the output/response */
  outputTokens?: number;
  /** Number of tokens used for thinking (Claude extended thinking) */
  thinkingTokens?: number;
  /** Number of tokens read from cache */
  cacheReadTokens?: number;
  /** Number of tokens written to cache */
  cacheWriteTokens?: number;
}

/**
 * Information about a citation/source from web search.
 */
export interface Citation {
  /** Index of the citation in the response */
  index: number;
  /** URL of the source */
  url: string;
  /** Title of the source page */
  title?: string;
  /** Snippet/excerpt from the source */
  snippet?: string;
}

/**
 * Type of artifact content.
 */
export type ArtifactType =
  | { type: 'code'; language: string }
  | { type: 'document' }
  | { type: 'html' }
  | { type: 'svg' }
  | { type: 'mermaid' }
  | { type: 'react' }
  | { type: 'markdown' }
  | { type: 'other'; name: string };

/**
 * Information about an artifact generated in a chat response.
 * Artifacts are standalone content pieces (code, documents, etc.) that
 * Claude generates separately from the main response text.
 */
export interface ArtifactInfo {
  /** Unique identifier for the artifact */
  id: string;
  /** Type of the artifact content */
  artifactType: ArtifactType;
  /** Title of the artifact */
  title?: string;
  /** Full content of the artifact */
  content?: string;
}

/**
 * A step in a deep research plan.
 */
export interface ResearchStep {
  /** Index of this step in the research plan */
  index: number;
  /** Human-readable description of what this step does */
  description: string;
  /** Search query for this step (if applicable) */
  query?: string;
}

/**
 * Status of a research step during deep research.
 */
export type ResearchStepStatus = 'pending' | 'in_progress' | 'completed' | 'failed' | 'skipped';

/**
 * Options for starting a deep research session.
 */
export interface DeepResearchOptions {
  /** Maximum research duration in milliseconds */
  maxDurationMs?: number;
  /** Maximum number of sources to include */
  maxSources?: number;
}

// ============================================================================
// Streaming Event Types
// ============================================================================

/**
 * Event emitted when streaming starts.
 */
export interface StreamStartedEvent {
  event: 'started';
  /** Message ID assigned by the service */
  messageId?: string;
  /** Model being used for this response */
  model?: string;
  /** Timestamp when streaming started */
  timestamp: Date;
}

/**
 * Event emitted when streaming completes successfully.
 */
export interface StreamCompletedEvent {
  event: 'completed';
  /** Message ID if available */
  messageId?: string;
  /** Token usage statistics */
  usage?: TokenUsage;
  /** Total duration in milliseconds */
  durationMs?: number;
  /**
   * The final, authoritative full response text (last complete DOM snapshot).
   *
   * Adapters that poll the DOM emit `text_delta` events for live display, but a
   * slow response can re-render (e.g. a reasoning summary collapses and the
   * answer re-flows) such that a later snapshot is not a prefix of the earlier
   * one — accumulating the deltas then double-counts the text. When this field
   * is present the consumer should treat it as the authoritative response and
   * ignore the accumulated deltas.
   */
  content?: string;
  /**
   * The files attached to the message (`SubmitOptions.attachments`), in the
   * order given, as the adapter sent them. Absent when none were requested.
   */
  attachments?: AttachedFileInfo[];
}

/**
 * Event emitted when streaming fails.
 */
export interface StreamFailedEvent {
  event: 'failed';
  /** Error message */
  error: string;
  /** Error code if available */
  errorCode?: string;
  /** Whether the error is recoverable (e.g., can retry) */
  recoverable: boolean;
}

/**
 * Event emitted for thinking/reasoning content deltas.
 */
export interface ThinkingDeltaEvent {
  event: 'thinking_delta';
  /** Thinking content chunk */
  content: string;
  /** Whether this is summarized (Claude 4) or full thinking */
  summarized: boolean;
}

/**
 * Event emitted when thinking/reasoning completes.
 */
export interface ThinkingCompleteEvent {
  event: 'thinking_complete';
  /** Total tokens used for thinking */
  tokenCount?: number;
  /** Thinking duration in milliseconds */
  durationMs?: number;
}

/**
 * Event emitted when a research plan is created (deep research).
 */
export interface ResearchPlanCreatedEvent {
  event: 'research_plan_created';
  /** Steps in the research plan */
  steps: ResearchStep[];
  /** Estimated total duration in milliseconds */
  estimatedDurationMs?: number;
}

/**
 * Event emitted when a research step status changes.
 */
export interface ResearchStepUpdateEvent {
  event: 'research_step_update';
  /** Index of the step being updated */
  stepIndex: number;
  /** New status of the step */
  status: ResearchStepStatus;
  /** Additional detail about the update */
  detail?: string;
}

/**
 * Event emitted when a research source is found.
 */
export interface ResearchSourceEvent {
  event: 'research_source';
  /** URL of the source */
  url: string;
  /** Title of the source page */
  title?: string;
  /** Snippet from the source */
  snippet?: string;
  /** Relevance score (0-1) */
  relevance?: number;
}

/**
 * Event emitted for text content deltas.
 */
export interface TextDeltaEvent {
  event: 'text_delta';
  /** Text content chunk */
  content: string;
}

/**
 * Event emitted when a code block starts.
 */
export interface CodeBlockStartEvent {
  event: 'code_block_start';
  /** Programming language of the code */
  language?: string;
  /** Filename if specified */
  filename?: string;
}

/**
 * Event emitted for code content deltas.
 */
export interface CodeDeltaEvent {
  event: 'code_delta';
  /** Code content chunk */
  content: string;
}

/**
 * Event emitted when a code block ends.
 */
export interface CodeBlockEndEvent {
  event: 'code_block_end';
}

/**
 * Event emitted when a tool/function call starts.
 */
export interface ToolCallStartEvent {
  event: 'tool_call_start';
  /** Unique identifier for this tool call */
  toolId: string;
  /** Name of the tool being called */
  toolName: string;
  /** Arguments passed to the tool */
  arguments: unknown;
}

/**
 * Event emitted when a tool/function call completes.
 */
export interface ToolCallEndEvent {
  event: 'tool_call_end';
  /** ID of the tool call that completed */
  toolId: string;
  /** Result of the tool call */
  result: unknown;
  /** Whether the tool call succeeded */
  success: boolean;
}

/**
 * Event emitted when artifact generation starts (Claude).
 */
export interface ArtifactStartEvent {
  event: 'artifact_start';
  /** Unique identifier for the artifact */
  artifactId: string;
  /** Type of artifact being generated */
  artifactType: ArtifactType;
  /** Title of the artifact */
  title?: string;
}

/**
 * Event emitted for artifact content deltas.
 */
export interface ArtifactDeltaEvent {
  event: 'artifact_delta';
  /** ID of the artifact receiving content */
  artifactId: string;
  /** Content chunk */
  content: string;
}

/**
 * Event emitted when artifact generation ends.
 */
export interface ArtifactEndEvent {
  event: 'artifact_end';
  /** ID of the completed artifact */
  artifactId: string;
}

/**
 * Event emitted when image generation starts.
 */
export interface ImageGenerationStartEvent {
  event: 'image_generation_start';
  /** Prompt used for generation */
  prompt: string;
  /** Number of images being generated */
  count: number;
}

/**
 * Event emitted when an image is generated.
 */
export interface ImageGeneratedEvent {
  event: 'image_generated';
  /** URL of the generated image */
  url: string;
  /** Index of this image (0-based) */
  index: number;
  /** Revised prompt used by the model */
  revisedPrompt?: string;
}

/**
 * Event emitted when a citation is found.
 */
export interface CitationEvent {
  event: 'citation';
  /** Index of the citation */
  index: number;
  /** URL of the source */
  url: string;
  /** Title of the source */
  title?: string;
  /** Snippet from the source */
  snippet?: string;
}

/**
 * Unified streaming events for chat interfaces.
 * These events capture all variations across different services.
 *
 * This is a discriminated union where each event type is distinguished
 * by its `event` property.
 */
export type ChatStreamEvent =
  // Lifecycle Events
  | StreamStartedEvent
  | StreamCompletedEvent
  | StreamFailedEvent
  // Thinking/Reasoning Events
  | ThinkingDeltaEvent
  | ThinkingCompleteEvent
  // Research Events (Deep Research)
  | ResearchPlanCreatedEvent
  | ResearchStepUpdateEvent
  | ResearchSourceEvent
  // Response Content Events
  | TextDeltaEvent
  | CodeBlockStartEvent
  | CodeDeltaEvent
  | CodeBlockEndEvent
  // Tool/Function Events
  | ToolCallStartEvent
  | ToolCallEndEvent
  // Artifact Events (Claude)
  | ArtifactStartEvent
  | ArtifactDeltaEvent
  | ArtifactEndEvent
  // Image/Media Events
  | ImageGenerationStartEvent
  | ImageGeneratedEvent
  // Citation Events
  | CitationEvent;

/**
 * Extract the event type string from a ChatStreamEvent.
 */
export type ChatStreamEventType = ChatStreamEvent['event'];

/**
 * Serializable version of ChatStreamEvent for JSON transport.
 * Converts Date to ISO string format.
 */
export type ChatStreamEventJson =
  | (Omit<StreamStartedEvent, 'timestamp'> & { timestamp: string })
  | StreamCompletedEvent
  | StreamFailedEvent
  | ThinkingDeltaEvent
  | ThinkingCompleteEvent
  | ResearchPlanCreatedEvent
  | ResearchStepUpdateEvent
  | ResearchSourceEvent
  | TextDeltaEvent
  | CodeBlockStartEvent
  | CodeDeltaEvent
  | CodeBlockEndEvent
  | ToolCallStartEvent
  | ToolCallEndEvent
  | ArtifactStartEvent
  | ArtifactDeltaEvent
  | ArtifactEndEvent
  | ImageGenerationStartEvent
  | ImageGeneratedEvent
  | CitationEvent;

/**
 * Convert a ChatStreamEvent to JSON-serializable format.
 */
export function chatStreamEventToJson(event: ChatStreamEvent): ChatStreamEventJson {
  if (event.event === 'started') {
    return {
      ...event,
      timestamp: event.timestamp.toISOString(),
    };
  }
  return event;
}

/**
 * Convert a ChatStreamEventJson back to ChatStreamEvent.
 */
export function chatStreamEventFromJson(json: ChatStreamEventJson): ChatStreamEvent {
  if (json.event === 'started') {
    return {
      ...json,
      timestamp: new Date(json.timestamp),
    };
  }
  return json;
}

// ============================================================================
// Chat History Types
// ============================================================================

/**
 * Options for listing chat sessions from history.
 */
export interface ListChatsOptions {
  /** Maximum number of chats to return */
  limit?: number;
  /** Offset for pagination (if supported) */
  offset?: number;
  /** Filter chats created after this date */
  after?: Date;
  /** Filter chats created before this date */
  before?: Date;
  /** Search query to filter chats (if supported) */
  search?: string;
}

/**
 * Summary information about a chat session.
 * Used in chat history listings.
 */
export interface ChatSummary {
  /** Unique identifier for the chat */
  id: string;
  /** Chat title (may be auto-generated from first message) */
  title?: string;
  /** Preview of the first/last message */
  preview?: string;
  /** When the chat was created */
  createdAt?: Date;
  /** When the chat was last updated */
  updatedAt?: Date;
  /** Number of messages in the chat (if known) */
  messageCount?: number;
  /** Model used in this chat (if known) */
  model?: string;
  /** URL to this chat */
  url?: string;
}

/**
 * Serializable version of ChatSummary for JSON transport.
 */
export interface ChatSummaryJson {
  id: string;
  title?: string;
  preview?: string;
  createdAt?: string;
  updatedAt?: string;
  messageCount?: number;
  model?: string;
  url?: string;
}

/**
 * Convert ChatSummary to JSON-serializable format.
 */
export function chatSummaryToJson(summary: ChatSummary): ChatSummaryJson {
  return {
    id: summary.id,
    title: summary.title,
    preview: summary.preview,
    createdAt: summary.createdAt?.toISOString(),
    updatedAt: summary.updatedAt?.toISOString(),
    messageCount: summary.messageCount,
    model: summary.model,
    url: summary.url,
  };
}

/**
 * Convert ChatSummaryJson back to ChatSummary.
 */
export function chatSummaryFromJson(json: ChatSummaryJson): ChatSummary {
  return {
    id: json.id,
    title: json.title,
    preview: json.preview,
    createdAt: json.createdAt ? new Date(json.createdAt) : undefined,
    updatedAt: json.updatedAt ? new Date(json.updatedAt) : undefined,
    messageCount: json.messageCount,
    model: json.model,
    url: json.url,
  };
}

/**
 * Raw, un-deduplicated thread/chat row produced by a sidebar scraper before it
 * is normalized into a {@link ChatSummary}. Shared intermediate shape used by
 * both `listChats` and the `ah threads list` (`listThreads`) path so the
 * dedup + limit tail lives in one place.
 */
export interface RawThreadSummary {
  id: string;
  title?: string;
  url?: string;
}

/**
 * A single normalized conversation turn used by the Markdown extractor. Shared
 * by the base `extractConversationMarkdown` and provider overrides that walk a
 * non-standard message DOM (e.g. Gemini's custom elements) so the role-heading
 * Markdown formatting is not duplicated per adapter.
 */
export interface ConversationTurn {
  role: 'user' | 'assistant' | 'system';
  content: string;
}

/**
 * Format for exporting chat conversations.
 */
export interface ExportFormat {
  type: 'json' | 'markdown' | 'html' | 'pdf';
}

/**
 * Result of exporting a chat conversation.
 */
export interface ExportedChat {
  /** Format the chat was exported in */
  format: ExportFormat;
  /** Exported content (string for text formats, Buffer for binary) */
  content: string | Buffer;
  /** Suggested filename for the export */
  filename: string;
}

/**
 * Options for sharing a chat.
 */
export interface ShareOptions {
  /** Whether to include the full conversation */
  includeFullConversation?: boolean;
  /** Expiration time for the share link */
  expiresAt?: Date;
}

/**
 * Result of sharing a chat.
 */
export interface ShareResult {
  /** URL of the shared chat */
  url: string;
  /** When the share link expires */
  expiresAt?: Date;
}

/**
 * Login status result from verifyLogin().
 */
export type LoginStatus =
  | { status: 'authenticated'; username?: string; tier?: string }
  | { status: 'not_authenticated' }
  | {
      status: 'unknown';
      /**
       * Set only by a read-only check ({@link VerifyLoginOptions.readOnly}):
       * the page is held by a gate that needs the user's answer, which the
       * check did not give.
       */
      gate?: LoginGate;
    };

/**
 * A page that stands between the visitor and the service and asks for an
 * answer: a terms-of-service update (`terms_gate`), a cookie or data-use
 * consent (`consent_required`), or a bot challenge (`challenge`).
 */
export type LoginGate = 'terms_gate' | 'consent_required' | 'challenge';

/** Options for an adapter's `verifyLogin`. */
export interface VerifyLoginOptions {
  /**
   * Observe only: never click a terms, consent or challenge control and never
   * navigate through a sign-in flow (Gemini's passive SSO). A gate is
   * reported as `unknown` with its `gate`. Default false, which keeps `ah
   * ask`'s behaviour (it dismisses Grok's terms gate and Google's consent
   * modal). The browser voice backend always passes true
   * (specs/Voice-Backend-System.md, "Profile and login").
   */
  readOnly?: boolean;
}
