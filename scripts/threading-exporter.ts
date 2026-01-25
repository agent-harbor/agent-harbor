/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * Threading Exporter - Email Threading for Message Branches
 *
 * Implements RFC 5322-compliant email threading for chat message branches.
 * Supports conversation trees with message edits and multiple response branches.
 *
 * Key Features:
 * - RFC 5322 Message-ID generation
 * - Email threading headers (In-Reply-To, References)
 * - EML file creation (standard email format)
 * - Conversation tree building
 * - Human-readable tree visualization
 *
 * References:
 * - RFC 5322: Internet Message Format: https://tools.ietf.org/html/rfc5322
 * - RFC 2822: Date format: https://tools.ietf.org/html/rfc2822#section-3.3
 * - Email threading: https://www.jwz.org/doc/threading.html
 * - Maildir format: https://cr.yp.to/proto/maildir.html
 */

import type {
  ChatMessage,
  ChatExport,
  ThreadingMetadata,
  ThreadNode,
  ConversationTree,
} from './chat-export-interfaces';

// =============================================================================
// Message-ID Generation (RFC 5322)
// =============================================================================

/**
 * Generate RFC 5322-compliant Message-ID
 *
 * Format: <{timestamp}.{index}.{chatId}@{service}.chat>
 *
 * Requirements from RFC 5322:
 * - Must be globally unique
 * - Format: <local-part@domain>
 * - Local part: ASCII alphanumeric, dots, hyphens
 * - Domain: ASCII alphanumeric, dots, hyphens
 *
 * Example: <1737820000.001.abc123@chatgpt.chat>
 *
 * @param service - Service name (ChatGPT, Claude, etc.)
 * @param chatId - Chat identifier
 * @param index - Message index within chat
 * @param timestamp - Optional timestamp (defaults to now)
 * @returns RFC 5322 Message-ID
 */
export function generateMessageId(
  service: string,
  chatId: string,
  index: number,
  timestamp?: number,
): string {
  // Use provided timestamp or current time (seconds since epoch)
  const ts = timestamp ?? Math.floor(Date.now() / 1000);

  // Sanitize service name: lowercase, alphanumeric only
  const sanitizedService = service.toLowerCase().replace(/[^a-z0-9]/g, '');

  // Sanitize chat ID: alphanumeric and hyphens only
  const sanitizedChatId = chatId.replace(/[^a-zA-Z0-9-]/g, '');

  // Zero-pad index to 3 digits
  const paddedIndex = String(index).padStart(3, '0');

  // Construct Message-ID following RFC 5322 format
  return `<${ts}.${paddedIndex}.${sanitizedChatId}@${sanitizedService}.chat>`;
}

/**
 * Parse Message-ID to extract components
 *
 * @param messageId - RFC 5322 Message-ID
 * @returns Parsed components or null if invalid
 */
export function parseMessageId(messageId: string): {
  timestamp: number;
  index: number;
  chatId: string;
  service: string;
} | null {
  // Remove angle brackets
  const cleaned = messageId.replace(/^<|>$/g, '');

  // Parse format: {timestamp}.{index}.{chatId}@{service}.chat
  const match = cleaned.match(/^(\d+)\.(\d+)\.([^@]+)@([^.]+)\.chat$/);
  if (!match) return null;

  return {
    timestamp: parseInt(match[1], 10),
    index: parseInt(match[2], 10),
    chatId: match[3],
    service: match[4],
  };
}

// =============================================================================
// Threading Metadata Generation
// =============================================================================

/**
 * Generate threading metadata for a message
 *
 * This assigns Message-ID, In-Reply-To, and References headers
 * based on the message's position in the conversation tree.
 *
 * @param service - Service name
 * @param chatId - Chat identifier
 * @param messageIndex - Message index (0-based)
 * @param parentMessageId - Parent message ID (for replies)
 * @param references - Full thread path (all ancestor message IDs)
 * @param editOf - Original message ID (if this is an edit)
 * @param version - Version number (1 = original, 2+ = edits)
 * @returns Threading metadata
 */
export function generateThreadingMetadata(
  service: string,
  chatId: string,
  messageIndex: number,
  parentMessageId?: string,
  references?: string[],
  editOf?: string,
  version?: number,
): ThreadingMetadata {
  const messageId = generateMessageId(service, chatId, messageIndex);

  const metadata: ThreadingMetadata = {
    messageId,
    version: version ?? 1,
  };

  // Set In-Reply-To (parent message)
  if (parentMessageId) {
    metadata.inReplyTo = parentMessageId;
  }

  // Set References (full thread path)
  if (references && references.length > 0) {
    metadata.references = [...references];
  } else if (parentMessageId) {
    // If no references provided but parent exists, start references chain
    metadata.references = [parentMessageId];
  }

  // Set edit metadata
  if (editOf) {
    metadata.editOf = editOf;
  }

  return metadata;
}

// =============================================================================
// EML File Generation (RFC 5322)
// =============================================================================

/**
 * Format date as RFC 2822 date string
 *
 * Required format: Day, DD Mon YYYY HH:MM:SS +0000
 * Example: Sat, 25 Jan 2026 12:00:00 +0000
 *
 * References:
 * - RFC 2822 Section 3.3: https://tools.ietf.org/html/rfc2822#section-3.3
 *
 * @param date - Date object (defaults to now)
 * @returns RFC 2822 date string
 */
export function formatRFC2822Date(date: Date = new Date()): string {
  const days = ['Sun', 'Mon', 'Tue', 'Wed', 'Thu', 'Fri', 'Sat'];
  const months = [
    'Jan',
    'Feb',
    'Mar',
    'Apr',
    'May',
    'Jun',
    'Jul',
    'Aug',
    'Sep',
    'Oct',
    'Nov',
    'Dec',
  ];

  const dayName = days[date.getUTCDay()];
  const day = String(date.getUTCDate()).padStart(2, '0');
  const month = months[date.getUTCMonth()];
  const year = date.getUTCFullYear();
  const hours = String(date.getUTCHours()).padStart(2, '0');
  const minutes = String(date.getUTCMinutes()).padStart(2, '0');
  const seconds = String(date.getUTCSeconds()).padStart(2, '0');

  return `${dayName}, ${day} ${month} ${year} ${hours}:${minutes}:${seconds} +0000`;
}

/**
 * Encode string for email header (handle non-ASCII characters)
 *
 * Uses RFC 2047 encoded-word syntax for non-ASCII characters.
 * ASCII characters are left as-is.
 *
 * References:
 * - RFC 2047: MIME Part Three: https://tools.ietf.org/html/rfc2047
 *
 * @param text - Text to encode
 * @returns Encoded text suitable for email headers
 */
export function encodeEmailHeader(text: string): string {
  // Check if text contains non-ASCII characters
  if (/^[\x20-\x7E]*$/.test(text)) {
    // All ASCII, no encoding needed
    return text;
  }

  // Encode as UTF-8 base64 (RFC 2047 encoded-word syntax)
  // Format: =?UTF-8?B?{base64}?=
  const encoded = Buffer.from(text, 'utf-8').toString('base64');
  return `=?UTF-8?B?${encoded}?=`;
}

/**
 * Escape email body content
 *
 * Ensures message body is properly formatted:
 * - Handles line breaks (CRLF)
 * - Escapes lines starting with "From " (mbox format conflict)
 *
 * @param content - Message content
 * @returns Escaped content
 */
export function escapeEmailBody(content: string): string {
  // Normalize line endings to CRLF (email standard)
  let escaped = content.replace(/\r\n|\r|\n/g, '\r\n');

  // Escape lines starting with "From " to prevent mbox format conflicts
  // This is important for Maildir compatibility
  escaped = escaped.replace(/^From /gm, '>From ');

  return escaped;
}

/**
 * Generate EML file content (RFC 5322 email format)
 *
 * Creates a standard email message with threading headers.
 *
 * Format:
 * ```
 * Message-ID: <unique-id>
 * From: sender
 * To: recipient
 * Date: RFC 2822 date
 * Subject: subject
 * [Threading headers: In-Reply-To, References, X-Edit-Of, etc.]
 * Content-Type: text/plain; charset=utf-8
 *
 * [Message body]
 * ```
 *
 * @param message - Chat message with threading metadata
 * @param service - Service name
 * @param chatTitle - Chat title (for subject line)
 * @returns EML file content
 */
export function generateEMLContent(
  message: ChatMessage,
  service: string,
  chatTitle: string,
): string {
  if (!message.threading) {
    throw new Error('Message must have threading metadata to generate EML');
  }

  const threading = message.threading;

  // Construct From/To addresses based on message role
  const fromAddress =
    message.role === 'user' ? 'user@example.com' : `assistant@${service.toLowerCase()}.chat`;
  const toAddress =
    message.role === 'user' ? `assistant@${service.toLowerCase()}.chat` : 'user@example.com';

  // Format date (use message timestamp if available)
  const date = message.timestamp ? new Date(message.timestamp) : new Date();
  const dateStr = formatRFC2822Date(date);

  // Encode subject (chat title)
  const subject = encodeEmailHeader(chatTitle);

  // Start building email headers
  const headers: string[] = [];

  // Required headers (RFC 5322)
  headers.push(`Message-ID: ${threading.messageId}`);
  headers.push(`From: ${fromAddress}`);
  headers.push(`To: ${toAddress}`);
  headers.push(`Date: ${dateStr}`);
  headers.push(`Subject: ${subject}`);

  // Threading headers
  if (threading.inReplyTo) {
    headers.push(`In-Reply-To: ${threading.inReplyTo}`);
  }

  if (threading.references && threading.references.length > 0) {
    // References should be space-separated list of message IDs
    headers.push(`References: ${threading.references.join(' ')}`);
  }

  // Custom headers for edit tracking
  if (threading.editOf) {
    headers.push(`X-Edit-Of: ${threading.editOf}`);
  }

  if (threading.version !== undefined) {
    headers.push(`X-Version: ${threading.version}`);
  }

  if (threading.branchId) {
    headers.push(`X-Branch-Id: ${threading.branchId}`);
  }

  // Add role and service headers for identification
  headers.push(`X-Message-Role: ${message.role}`);
  headers.push(`X-Chat-Service: ${service}`);

  // Content-Type header
  headers.push('Content-Type: text/plain; charset=utf-8');
  headers.push('Content-Transfer-Encoding: 8bit');

  // Join headers with CRLF (RFC 5322 requires CRLF line endings)
  const headerBlock = headers.join('\r\n');

  // Escape message body
  const body = escapeEmailBody(message.content);

  // Construct complete email: headers + blank line + body
  // RFC 5322 requires blank line between headers and body
  return `${headerBlock}\r\n\r\n${body}\r\n`;
}

// =============================================================================
// Conversation Tree Building
// =============================================================================

/**
 * Build conversation tree from messages
 *
 * Analyzes threading metadata to construct a tree structure
 * showing all conversation branches and edit relationships.
 *
 * @param chatExport - Chat export with messages
 * @returns Conversation tree
 */
export function buildConversationTree(chatExport: ChatExport): ConversationTree {
  const tree: ConversationTree = {
    chatId: chatExport.metadata.chatId,
    service: chatExport.metadata.service,
    rootMessages: [],
    threads: new Map<string, ThreadNode>(),
  };

  // Build thread nodes from messages
  for (const message of chatExport.messages) {
    if (!message.threading) continue;

    const threading = message.threading;

    const node: ThreadNode = {
      messageId: threading.messageId,
      parentId: threading.inReplyTo,
      children: [],
      isEdit: !!threading.editOf,
      editOf: threading.editOf,
      version: threading.version ?? 1,
    };

    tree.threads.set(threading.messageId, node);

    // Track root messages (no parent)
    if (!threading.inReplyTo) {
      tree.rootMessages.push(threading.messageId);
    }
  }

  // Build parent-child relationships
  for (const [_messageId, node] of Array.from(tree.threads.entries())) {
    if (node.parentId) {
      const parent = tree.threads.get(node.parentId);
      if (parent) {
        parent.children.push(node.messageId);
      }
    }
  }

  return tree;
}

/**
 * Generate human-readable tree visualization
 *
 * Creates ASCII art representation of conversation tree.
 *
 * Example output:
 * ```
 * Chat: abc123 (ChatGPT)
 * └─ msg-001: "Original question" (user)
 *    ├─ msg-002: "Assistant response" (assistant)
 *    └─ msg-003: "Edited question" (user) [Edit of msg-001, v2]
 *       └─ msg-004: "New response" (assistant)
 * ```
 *
 * @param chatExport - Chat export with messages
 * @param tree - Conversation tree
 * @param maxContentLength - Maximum content preview length (default: 50)
 * @returns Human-readable tree string
 */
export function generateTreeVisualization(
  chatExport: ChatExport,
  tree: ConversationTree,
  maxContentLength: number = 50,
): string {
  const lines: string[] = [];

  // Add header
  lines.push(`Chat: ${tree.chatId} (${tree.service})`);

  // Build message lookup map
  const messageMap = new Map<string, ChatMessage>();
  for (const message of chatExport.messages) {
    if (message.threading) {
      messageMap.set(message.threading.messageId, message);
    }
  }

  /**
   * Recursively render tree node
   *
   * @param messageId - Current message ID
   * @param prefix - Line prefix for indentation
   * @param isLast - Is this the last child?
   */
  function renderNode(messageId: string, prefix: string, isLast: boolean): void {
    const node = tree.threads.get(messageId);
    if (!node) return;

    const message = messageMap.get(messageId);
    if (!message) return;

    // Determine branch characters
    const branch = isLast ? '└─ ' : '├─ ';
    const childPrefix = prefix + (isLast ? '   ' : '│  ');

    // Format content preview (truncate and escape newlines)
    let content = message.content.replace(/\n/g, ' ').trim();
    if (content.length > maxContentLength) {
      content = content.substring(0, maxContentLength) + '...';
    }

    // Build line components
    const parts = [messageId, `"${content}"`, `(${message.role})`];

    // Add edit information
    if (node.isEdit && node.editOf) {
      parts.push(`[Edit of ${node.editOf}, v${node.version}]`);
    }

    // Construct line
    const line = prefix + branch + parts.join(': ');
    lines.push(line);

    // Render children
    for (let i = 0; i < node.children.length; i++) {
      const childId = node.children[i];
      const childIsLast = i === node.children.length - 1;
      renderNode(childId, childPrefix, childIsLast);
    }
  }

  // Render all root messages
  for (let i = 0; i < tree.rootMessages.length; i++) {
    const rootId = tree.rootMessages[i];
    const isLast = i === tree.rootMessages.length - 1;
    renderNode(rootId, '', isLast);
  }

  return lines.join('\n');
}

// =============================================================================
// Message Threading Assignment
// =============================================================================

/**
 * Assign threading metadata to messages
 *
 * This is a simple implementation that treats messages as a linear thread.
 * For full branch support, this should be enhanced to detect edits and
 * build proper parent-child relationships.
 *
 * @param messages - Messages to assign threading metadata
 * @param service - Service name
 * @param chatId - Chat identifier
 * @returns Messages with threading metadata assigned
 */
export function assignThreadingMetadata(
  messages: ChatMessage[],
  service: string,
  chatId: string,
): ChatMessage[] {
  const threaded: ChatMessage[] = [];
  let previousMessageId: string | undefined;
  const references: string[] = [];

  for (let i = 0; i < messages.length; i++) {
    const message = { ...messages[i] };

    // Generate threading metadata
    const threading = generateThreadingMetadata(
      service,
      chatId,
      i,
      previousMessageId,
      references.length > 0 ? [...references] : undefined,
    );

    message.threading = threading;
    threaded.push(message);

    // Update references chain for next message
    if (threading.messageId) {
      references.push(threading.messageId);
      previousMessageId = threading.messageId;
    }
  }

  return threaded;
}
