/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * Shared abstractions for chat export system
 *
 * This file defines the core interfaces and types used across all chat exporters.
 * Following the Maildir architecture, exports are managed in three states:
 * - new/: Discovered but not yet downloaded
 * - tmp/: Currently being downloaded
 * - cur/: Fully downloaded
 */

import type { Page } from 'playwright';

// =============================================================================
// Core Data Structures
// =============================================================================

/**
 * Metadata for a discovered chat
 * Stored in new/ during discovery phase
 */
export interface ChatMetadata {
  chatId: string; // Unique identifier from the service
  url: string; // Full URL to the chat
  title: string; // Chat title/name
  service: string; // Service name (ChatGPT, Claude, etc.)
  discoveredAt: string; // ISO timestamp when chat was discovered
  lastSyncedAt?: string; // ISO timestamp of last successful sync (for incremental updates)
  messageCount?: number; // Number of messages in the chat (for change detection)
  updatedAt?: string; // ISO timestamp of last update (if different from discoveredAt)
}

/**
 * Metadata for a file attachment
 * Used to track files shared in chat conversations
 */
export interface AttachmentMetadata {
  filename: string; // Original filename
  path: string; // Relative path within export directory (e.g., "attachments/chatid/image.png")
  type: string; // MIME type (e.g., "image/png", "application/pdf")
  size: number; // File size in bytes
  url: string; // Original URL from the service
  downloadedAt?: string; // ISO timestamp when downloaded
  sha256?: string; // Optional hash for verification
}

/**
 * Metadata for a Canvas/Artifact document
 * Represents secondary documents created alongside chat conversations
 *
 * Examples:
 * - ChatGPT Canvas: Side-by-side editing interface for text/code
 * - Claude Artifacts: Interactive elements (React, HTML, Mermaid diagrams)
 *
 * References:
 * - ChatGPT Canvas: https://openai.com/index/introducing-canvas/
 * - Claude Artifacts: https://support.claude.com/en/articles/9487310-what-are-artifacts-and-how-do-i-use-them
 */
export interface CanvasMetadata {
  id: string; // Unique identifier for this canvas/artifact
  type: string; // Content type (markdown, javascript, python, html, react, mermaid, svg, etc.)
  content: string; // Document content (text, code, HTML, etc.)
  title?: string; // Optional title/name
  language?: string; // Programming language for code blocks
  version?: number; // Version number (if service tracks versions)
  createdAt?: string; // ISO timestamp when created
  updatedAt?: string; // ISO timestamp when last updated
}

/**
 * Reference to a Canvas/Artifact in a message
 * Links a chat message to its associated canvas/artifact files
 */
export interface CanvasReference {
  id: string; // Canvas/artifact identifier
  type: string; // Content type
  path: string; // Relative path to canvas file (e.g., "canvas/chatid/canvas-001.md")
  versions?: Array<{
    // Optional version history
    version: number;
    path: string;
  }>;
}

/**
 * Reference to a source cited in a message
 * Links to web pages, articles, papers, or other external resources used
 *
 * Examples:
 * - ChatGPT: Web search results shown with numbered citations
 * - Claude: Source links in responses with expandable sections
 * - Perplexity: Inline numbered citations linking to sources
 * - Gemini: Deep research cites sources with links
 * - Grok: DeepSearch results with X/Twitter data
 */
export interface SourceReference {
  url: string; // Source URL
  title?: string; // Source title or description
  snippet?: string; // Relevant excerpt from the source
  position?: number; // Citation number (e.g., [1], [2], etc.)
  accessedAt?: string; // ISO timestamp when source was accessed
}

/**
 * Tool invocation during response generation
 * Records when AI used tools like web search, calculator, code interpreter, etc.
 *
 * Examples:
 * - Web search: { name: "web_search", input: { query: "..." }, output: [...] }
 * - Calculator: { name: "calculator", input: "2+2", output: "4" }
 * - Code interpreter: { name: "python", input: "print('hello')", output: "hello" }
 */
export interface ToolInvocation {
  name: string; // Tool name (web_search, calculator, python, etc.)
  input?: any; // Tool input parameters (query, expression, code, etc.)
  output?: any; // Tool output/result
  timestamp?: string; // ISO timestamp when tool was invoked
}

/**
 * Inline citation linking message content to sources
 * Maps citations in message text (like [1], [2]) to SourceReference entries
 *
 * This helps preserve the relationship between cited text and its sources.
 */
export interface Citation {
  text: string; // Cited text from message content
  source?: number; // Index into sources array (0-based)
  position?: number; // Character position in message content
}

/**
 * Message metadata capturing AI reasoning and sources
 * This data is analogous to email headers (References, In-Reply-To) and quoted text.
 *
 * Email Mapping:
 * - thinking → X-Reasoning header (custom header with reasoning text)
 * - sources → References/See-Also (list of URLs)
 * - citations → Quoted text (> prefix)
 * - searches → X-Search-Query header (queries used to find information)
 * - tools → X-Tool-Use header (JSON of tool invocations)
 *
 * Many AI services show this context when you click "Sources" or "Thinking":
 * - Claude: Shows reasoning steps and web sources
 * - ChatGPT: Displays search results and references
 * - Perplexity: Lists all sources with citations
 * - Gemini: Deep research mode shows thought process
 * - Grok: DeepSearch shows sources and reasoning
 *
 * This metadata preserves the complete context of how the AI arrived at its response.
 */
export interface MessageMetadata {
  thinking?: string; // AI's reasoning process (extended thinking, chain of thought)
  sources?: SourceReference[]; // Web sources cited in the response
  searches?: string[]; // Search queries performed
  tools?: ToolInvocation[]; // Tools invoked (web search, calculator, code, etc.)
  citations?: Citation[]; // Inline citations linking to sources
}

/**
 * Threading metadata for message branching support
 *
 * AI chat services allow editing messages, which creates conversation branches.
 * This maps perfectly to email threading using Message-ID and In-Reply-To headers.
 *
 * Email Threading Model:
 * - messageId: RFC 5322 Message-ID header (unique identifier)
 * - inReplyTo: RFC 5322 In-Reply-To header (parent message ID)
 * - references: RFC 5322 References header (full thread path)
 * - editOf: Custom X-Edit-Of header (indicates this is an edit)
 * - version: Custom X-Version header (version number for edits)
 * - branchId: Custom X-Branch-Id header (conversation branch identifier)
 *
 * Example thread structure:
 * ```
 * └─ Original question (msg-001)
 *    ├─ Assistant response (msg-002)
 *    └─ Edited question (msg-003) [Edit of msg-001]
 *       └─ New assistant response (msg-004)
 * ```
 *
 * References:
 * - RFC 5322: Internet Message Format: https://tools.ietf.org/html/rfc5322
 * - Email threading: https://www.jwz.org/doc/threading.html
 */
export interface ThreadingMetadata {
  messageId: string; // Unique message ID in RFC 5322 format: <local-part@domain>
  inReplyTo?: string; // Parent message ID (if this is a reply or edit)
  references?: string[]; // Full thread path (all ancestor message IDs)
  editOf?: string; // Original message ID (if this is an edit of another message)
  version?: number; // Version number for edits (1 = original, 2+ = edits)
  branchId?: string; // Conversation branch identifier
}

/**
 * Thread node in conversation tree
 *
 * Represents a single message and its relationships in the thread tree.
 * Used to build and navigate conversation branches.
 */
export interface ThreadNode {
  messageId: string; // Unique message ID
  parentId?: string; // Parent message ID (undefined for root messages)
  children: string[]; // Child message IDs
  isEdit: boolean; // True if this is an edit of another message
  editOf?: string; // Original message ID (if isEdit is true)
  version: number; // Version number (1 = original, 2+ = edits)
}

/**
 * Conversation tree structure
 *
 * Complete representation of a conversation with all branches.
 * Provides a navigable tree structure for thread visualization.
 */
export interface ConversationTree {
  chatId: string; // Chat identifier
  service: string; // Service name (ChatGPT, Claude, etc.)
  rootMessages: string[]; // Root-level message IDs (no parent)
  threads: Map<string, ThreadNode>; // Message ID → thread node mapping
}

/**
 * A single message in a chat
 */
export interface ChatMessage {
  role: 'user' | 'assistant';
  content: string; // Message text (markdown preserved)
  timestamp?: string; // ISO timestamp (if available)
  attachments?: AttachmentMetadata[]; // Array of attached files
  canvas?: CanvasReference; // Optional reference to canvas/artifact document
  metadata?: MessageMetadata; // Optional metadata (thinking, sources, citations, tools)
  threading?: ThreadingMetadata; // Optional threading metadata (for message branches)
}

/**
 * Complete chat export
 * Stored in cur/ after successful download
 */
export interface ChatExport {
  metadata: ChatMetadata;
  messages: ChatMessage[];
  exportedAt?: string; // ISO timestamp when export completed (deprecated - use metadata.lastSyncedAt)
  messageCount?: number; // Number of messages (deprecated - use metadata.messageCount)
}

// =============================================================================
// Service Configuration
// =============================================================================

/**
 * Configuration for a chat service
 * Defines how to discover and extract chats
 */
export interface ServiceConfig {
  name: string; // Display name (e.g., "ChatGPT")
  url: string; // Base URL
  chatListUrl?: string; // URL to list all chats (if different from base)
  chatLinkSelector: string; // CSS selector for chat links
  chatUrlPattern: RegExp; // Pattern to extract chat ID from URL

  // Optional: Message extraction hints
  messageContainerSelector?: string; // Container element for messages
  userMessageIndicator?: string; // Selector/pattern for user messages
  assistantMessageIndicator?: string; // Selector/pattern for assistant messages
  titleSelector?: string; // Selector for chat title

  // Optional: Special handling
  requiresVisible?: boolean; // Must run in visible mode (Cloudflare, etc.)
  scrollContainer?: string; // Scrollable container for infinite scroll
  hasCommandMenu?: boolean; // Has "See all" dialog for full history
}

// =============================================================================
// Service Adapter Interface
// =============================================================================

/**
 * Base interface for service-specific chat exporters
 * Each service implements this to provide custom extraction logic
 */
export interface IChatServiceAdapter {
  /**
   * Service configuration
   */
  readonly config: ServiceConfig;

  /**
   * List all chats from the service
   *
   * @param page - Playwright page (already navigated to service)
   * @returns Array of chat metadata
   *
   * Note: Adapters should populate messageCount in ChatMetadata if available
   * from the chat list UI. This enables incremental sync to detect changes
   * without downloading full chat content.
   */
  listChats(page: Page): Promise<ChatMetadata[]>;

  /**
   * Extract messages from a specific chat
   *
   * @param page - Playwright page (navigated to chat URL)
   * @param metadata - Chat metadata
   * @returns Array of messages
   */
  extractMessages(page: Page, metadata: ChatMetadata): Promise<ChatMessage[]>;

  /**
   * Load chat and extract all messages with proper scrolling support
   * This is the primary method for complete chat download
   *
   * @param page - Playwright page (already navigated to chat URL)
   * @param metadata - Chat metadata
   * @returns Array of messages
   */
  loadAndExtractMessages(page: Page, metadata: ChatMetadata): Promise<ChatMessage[]>;

  /**
   * Optional: Navigate to chat list
   * Override if service needs special navigation
   *
   * @param page - Playwright page
   */
  navigateToChatList?(page: Page): Promise<void>;

  /**
   * Optional: Handle infinite scroll
   * Override if service has lazy-loaded chat list
   *
   * @param page - Playwright page
   * @returns Number of chats loaded
   */
  handleInfiniteScroll?(page: Page): Promise<number>;

  /**
   * Optional: Get quick metadata for a chat without full download
   * Used for incremental sync to detect changes
   *
   * This method should navigate to the chat and extract basic info
   * like message count without downloading all message content.
   *
   * @param page - Playwright page
   * @param metadata - Basic chat metadata
   * @returns Updated metadata with messageCount if available
   */
  getQuickMetadata?(page: Page, metadata: ChatMetadata): Promise<ChatMetadata>;

  /**
   * Optional: Extract file attachments from a message element
   * Used to find and download files shared in chat messages
   *
   * @param page - Playwright page
   * @param messageElement - DOM element containing the message
   * @param chatId - Chat ID for organizing attachments
   * @returns Array of attachment metadata (without downloading files)
   */
  extractAttachments?(
    page: Page,
    messageElement: any,
    chatId: string,
  ): Promise<AttachmentMetadata[]>;

  /**
   * Optional: Extract Canvas/Artifact documents from a message element
   * Used to find secondary documents (Canvas, Artifacts) created alongside chat
   *
   * Canvas/Artifacts are side-by-side editing interfaces that create standalone
   * documents (code, text, HTML, React components) separate from chat messages.
   *
   * Examples:
   * - ChatGPT Canvas: Side-by-side editor with version control
   * - Claude Artifacts: Interactive previews (React, HTML, Mermaid, etc.)
   *
   * @param page - Playwright page
   * @param messageElement - DOM element containing the message
   * @param chatId - Chat ID for organizing canvas files
   * @returns Array of canvas metadata (without downloading/saving files)
   */
  extractCanvas?(page: Page, messageElement: any, chatId: string): Promise<CanvasMetadata[]>;

  /**
   * Optional: Extract message metadata (thinking, sources, citations, tools)
   * Used to capture AI reasoning, web sources, search queries, and tool usage
   *
   * This preserves the context of how the AI arrived at its response.
   * Many services show this information when you click "Sources" or "Thinking".
   *
   * Examples:
   * - Claude: Shows reasoning steps and web sources
   * - ChatGPT: Displays search results and references
   * - Perplexity: Lists all sources with citations
   * - Gemini: Deep research mode shows thought process
   * - Grok: DeepSearch shows sources and reasoning
   *
   * Detection strategies:
   * - Look for "Thinking...", "Reasoning...", or similar indicators
   * - Check for "Sources", "References", "Citations" sections
   * - Find expandable sections (may need clicking to reveal)
   * - Parse numbered citations [1], [2], etc.
   * - Extract search query indicators
   * - Identify tool usage (web search, calculator, code interpreter)
   *
   * @param page - Playwright page
   * @param messageElement - DOM element containing the message
   * @returns Message metadata (or undefined if none found)
   */
  extractMetadata?(page: Page, messageElement: any): Promise<MessageMetadata | undefined>;

  /**
   * Optional: Detect and extract message edit history
   * Used to identify message branches created by editing
   *
   * AI chat services allow editing messages, creating conversation branches:
   * 1. User sends message A
   * 2. Assistant responds with B
   * 3. User edits A → creates A', which gets response B'
   * 4. Now there are two branches: A→B and A'→B'
   *
   * This method should:
   * - Detect if a message has been edited (edit indicators, version numbers)
   * - Extract all versions of a message
   * - Determine parent-child relationships between versions
   * - Return version information for threading
   *
   * Service-specific strategies:
   * - ChatGPT: "Edit" buttons, multiple versions visible
   * - Claude: Edit button on hover, previous versions shown
   * - Gemini: Edit functionality detection
   * - Grok: Edit UI elements and version tracking
   *
   * @param page - Playwright page
   * @param messageElement - DOM element containing the message
   * @returns Edit information (original message ID, version number, etc.)
   */
  detectEdits?(
    page: Page,
    messageElement: any,
  ): Promise<{ isEdit: boolean; editOf?: string; version?: number } | undefined>;
}

// =============================================================================
// Maildir State Management
// =============================================================================

/**
 * Maildir statistics
 */
export interface MaildirStats {
  new: number; // Chats queued for download
  tmp: number; // Chats currently downloading
  cur: number; // Chats fully downloaded
}

/**
 * Maildir manager interface
 */
export interface IMaildirManager {
  /**
   * Add a discovered chat to new/
   */
  addDiscoveredChat(metadata: ChatMetadata): void;

  /**
   * Check if chat is already downloaded (in cur/)
   */
  isChatDownloaded(chatId: string): boolean;

  /**
   * Check if chat is already queued (in new/)
   */
  isChatQueued(chatId: string): boolean;

  /**
   * Claim a chat for downloading (atomic new/ → tmp/)
   * Returns null if no chats available
   */
  claimChatForDownload(): { filename: string; metadata: ChatMetadata } | null;

  /**
   * Complete a chat download (atomic tmp/ → cur/)
   */
  completeChatDownload(filename: string, chatExport: ChatExport): void;

  /**
   * Fail a chat download (atomic tmp/ → new/)
   */
  failChatDownload(filename: string): void;

  /**
   * Resume interrupted downloads (bulk tmp/ → new/)
   * @returns Number of chats moved
   */
  resumeInterrupted(): number;

  /**
   * Get Maildir statistics
   */
  getStats(): MaildirStats;

  /**
   * List chats in a directory
   */
  listChats(directory: 'new' | 'tmp' | 'cur'): ChatMetadata[];
}

// =============================================================================
// Message Extraction Patterns
// =============================================================================

/**
 * Common message extraction patterns
 * Used to categorize extraction strategies
 */
export enum MessageExtractionPattern {
  /** Custom web components (e.g., Gemini's user-query/model-response) */
  CUSTOM_ELEMENTS = 'custom_elements',

  /** Data attributes (e.g., ChatGPT's data-message-author-role) */
  DATA_ATTRIBUTES = 'data_attributes',

  /** Button proximity (e.g., Grok's Edit/Like buttons) */
  BUTTON_PROXIMITY = 'button_proximity',

  /** ARIA roles and articles (e.g., Claude's article elements) */
  ARIA_ARTICLES = 'aria_articles',

  /** Class-based (e.g., .user-message, .assistant-message) */
  CLASS_BASED = 'class_based',
}

/**
 * Extraction metadata
 * Documents which pattern a service uses
 */
export interface ExtractionMetadata {
  pattern: MessageExtractionPattern;
  selectors: {
    userMessage: string;
    assistantMessage: string;
    messageContent?: string;
  };
  notes?: string;
}

// =============================================================================
// Browser Automation
// =============================================================================

/**
 * Options for browser automation
 */
export interface BrowserOptions {
  headless?: boolean;
  profilePath?: string;
  timeout?: number;
  viewport?: { width: number; height: number };
}

/**
 * Download options
 */
export interface DownloadOptions {
  service: string;
  outputDir?: string;
  visible?: boolean;
  debug?: boolean;
  limit?: number;
  chatUrl?: string;
  workers?: number;
}

// =============================================================================
// Utility Types
// =============================================================================

/**
 * Result type for operations that can fail
 */
export type Result<T, E = Error> = { success: true; value: T } | { success: false; error: E };

/**
 * Progress callback for long-running operations
 */
export type ProgressCallback = (current: number, total: number, message?: string) => void;
