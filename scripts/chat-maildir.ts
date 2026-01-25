#!/usr/bin/env npx ts-node
/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * Chat Export using Maildir Architecture
 *
 * Implements a Maildir-inspired system for managing chat exports:
 * - new/ : Chats discovered but not yet downloaded
 * - tmp/ : Chats currently being downloaded
 * - cur/ : Chats fully downloaded
 *
 * This enables:
 * - Parallel downloads
 * - Resume capability
 * - Incremental sync
 * - Lock-free operation
 *
 * References:
 * - https://cr.yp.to/proto/maildir.html
 * - https://en.wikipedia.org/wiki/Maildir
 */

import * as fs from 'fs';
import * as path from 'path';

// Import types from the central interfaces file
// This ensures consistency and allows using the enhanced metadata fields
import type { ChatMetadata, ChatMessage, ChatExport } from './chat-export-interfaces';

// Import threading utilities for EML export
import {
  generateEMLContent,
  buildConversationTree,
  generateTreeVisualization,
  assignThreadingMetadata,
} from './threading-exporter';

// =============================================================================
// Types (re-exported for backward compatibility)
// =============================================================================

export type { ChatMetadata, ChatMessage, ChatExport };

// =============================================================================
// ChatMaildir - Core Maildir implementation for chat exports
// =============================================================================

class ChatMaildir {
  private baseDir: string;
  private service: string;

  constructor(baseDir: string, service: string) {
    this.baseDir = baseDir;
    this.service = service;
    this.ensureDirectories();
  }

  /**
   * Ensure Maildir directory structure exists
   */
  private ensureDirectories(): void {
    const servicePath = path.join(this.baseDir, this.service);
    for (const dir of ['tmp', 'new', 'cur']) {
      const dirPath = path.join(servicePath, dir);
      if (!fs.existsSync(dirPath)) {
        fs.mkdirSync(dirPath, { recursive: true });
      }
    }
  }

  /**
   * Generate unique filename following Maildir convention
   * Format: {timestamp}.{chatid}.{service}
   */
  private generateFilename(chatId: string): string {
    const timestamp = Date.now();
    const sanitizedId = chatId.replace(/[/:]/g, '_');
    return `${timestamp}.${sanitizedId}.${this.service}`;
  }

  /**
   * Parse filename to extract chat ID
   */
  private parseFilename(filename: string): string {
    const parts = filename.split('.');
    if (parts.length < 3) {
      throw new Error(`Invalid filename format: ${filename}`);
    }
    // parts[1] is the chat ID (sanitized)
    return parts[1];
  }

  /**
   * Add a newly discovered chat to new/
   * Creates a stub file with metadata
   */
  addDiscoveredChat(metadata: ChatMetadata): void {
    const filename = this.generateFilename(metadata.chatId);
    const filepath = path.join(this.baseDir, this.service, 'new', filename);

    // Check if already exists in cur/ or new/
    if (this.isChatDownloaded(metadata.chatId) || this.isChatQueued(metadata.chatId)) {
      return; // Skip duplicates
    }

    // Write metadata stub
    fs.writeFileSync(filepath, JSON.stringify(metadata, null, 2));
  }

  /**
   * Check if chat is already downloaded (exists in cur/)
   */
  isChatDownloaded(chatId: string): boolean {
    const curDir = path.join(this.baseDir, this.service, 'cur');
    if (!fs.existsSync(curDir)) return false;

    const files = fs.readdirSync(curDir);
    return files.some(f => {
      try {
        return this.parseFilename(f) === chatId.replace(/[/:]/g, '_');
      } catch {
        return false;
      }
    });
  }

  /**
   * Check if chat is already queued (exists in new/)
   */
  isChatQueued(chatId: string): boolean {
    const newDir = path.join(this.baseDir, this.service, 'new');
    if (!fs.existsSync(newDir)) return false;

    const files = fs.readdirSync(newDir);
    return files.some(f => {
      try {
        return this.parseFilename(f) === chatId.replace(/[/:]/g, '_');
      } catch {
        return false;
      }
    });
  }

  /**
   * Claim a chat for downloading (move from new/ to tmp/)
   * Returns null if no chats available
   */
  claimChatForDownload(): { filename: string; metadata: ChatMetadata } | null {
    const newDir = path.join(this.baseDir, this.service, 'new');
    const tmpDir = path.join(this.baseDir, this.service, 'tmp');

    if (!fs.existsSync(newDir)) return null;

    const files = fs.readdirSync(newDir);
    if (files.length === 0) return null;

    // Claim the first available chat
    const filename = files[0];
    const srcPath = path.join(newDir, filename);
    const destPath = path.join(tmpDir, filename);

    // Read metadata before moving
    const metadata = JSON.parse(fs.readFileSync(srcPath, 'utf-8')) as ChatMetadata;

    // Atomic move: new/ → tmp/
    fs.renameSync(srcPath, destPath);

    return { filename, metadata };
  }

  /**
   * Complete a chat download (move from tmp/ to cur/)
   *
   * This method handles the chat JSON file and any associated files:
   * - Attachments: stored in attachments/{chatid}/ directory
   * - Canvas/Artifacts: stored in canvas/{chatid}/ directory
   *
   * Both attachments and canvas files are stored alongside the chat file in cur/
   *
   * @param filename - Filename in tmp/
   * @param chatExport - Chat export data
   * @param attachmentsSourceDir - Optional directory containing downloaded attachments
   * @param canvasSourceDir - Optional directory containing canvas/artifact files
   */
  completeChatDownload(
    filename: string,
    chatExport: ChatExport,
    attachmentsSourceDir?: string,
    canvasSourceDir?: string,
  ): void {
    const tmpPath = path.join(this.baseDir, this.service, 'tmp', filename);
    const curPath = path.join(this.baseDir, this.service, 'cur', filename);

    // Populate metadata fields for incremental sync
    chatExport.metadata.lastSyncedAt = new Date().toISOString();
    chatExport.metadata.messageCount = chatExport.messages.length;

    // If this is an initial download (not an update), set updatedAt = discoveredAt
    if (!chatExport.metadata.updatedAt) {
      chatExport.metadata.updatedAt = chatExport.metadata.discoveredAt;
    }

    // Write full export to tmp/
    fs.writeFileSync(tmpPath, JSON.stringify(chatExport, null, 2));

    // Handle attachments if provided
    if (attachmentsSourceDir && fs.existsSync(attachmentsSourceDir)) {
      const curDir = path.join(this.baseDir, this.service, 'cur');
      const attachmentsDestDir = path.join(curDir, 'attachments', chatExport.metadata.chatId);

      // Ensure destination directory exists
      if (!fs.existsSync(attachmentsDestDir)) {
        fs.mkdirSync(attachmentsDestDir, { recursive: true });
      }

      // Move all files from source to destination
      const files = fs.readdirSync(attachmentsSourceDir);
      for (const file of files) {
        const srcPath = path.join(attachmentsSourceDir, file);
        const destPath = path.join(attachmentsDestDir, file);

        // Skip directories - only process files
        if (fs.statSync(srcPath).isDirectory()) {
          continue;
        }

        // Copy file (use rename if on same filesystem, otherwise copy)
        try {
          fs.renameSync(srcPath, destPath);
        } catch {
          // If rename fails (cross-device), fall back to copy
          fs.copyFileSync(srcPath, destPath);
          fs.unlinkSync(srcPath);
        }
      }

      // Remove source directory if empty
      try {
        fs.rmdirSync(attachmentsSourceDir);
      } catch {
        // Directory not empty or other error - ignore
      }
    }

    // Handle canvas/artifacts if provided
    // Canvas files follow the same pattern as attachments: canvas/{chatid}/
    if (canvasSourceDir && fs.existsSync(canvasSourceDir)) {
      const curDir = path.join(this.baseDir, this.service, 'cur');
      const canvasDestDir = path.join(curDir, 'canvas', chatExport.metadata.chatId);

      // Ensure destination directory exists
      if (!fs.existsSync(canvasDestDir)) {
        fs.mkdirSync(canvasDestDir, { recursive: true });
      }

      // Move all files from source to destination
      const files = fs.readdirSync(canvasSourceDir);
      for (const file of files) {
        const srcPath = path.join(canvasSourceDir, file);
        const destPath = path.join(canvasDestDir, file);

        // Skip directories - only process files
        if (fs.statSync(srcPath).isDirectory()) {
          continue;
        }

        // Copy file (use rename if on same filesystem, otherwise copy)
        try {
          fs.renameSync(srcPath, destPath);
        } catch {
          // If rename fails (cross-device), fall back to copy
          fs.copyFileSync(srcPath, destPath);
          fs.unlinkSync(srcPath);
        }
      }

      // Remove source directory if empty
      try {
        fs.rmdirSync(canvasSourceDir);
      } catch {
        // Directory not empty or other error - ignore
      }
    }

    // Atomic move: tmp/ → cur/
    fs.renameSync(tmpPath, curPath);
  }

  /**
   * Fail a chat download (move from tmp/ back to new/)
   */
  failChatDownload(filename: string): void {
    const tmpPath = path.join(this.baseDir, this.service, 'tmp', filename);
    const newPath = path.join(this.baseDir, this.service, 'new', filename);

    if (fs.existsSync(tmpPath)) {
      fs.renameSync(tmpPath, newPath);
    }
  }

  /**
   * Resume interrupted downloads (move all tmp/ → new/)
   */
  resumeInterrupted(): number {
    const tmpDir = path.join(this.baseDir, this.service, 'tmp');
    const newDir = path.join(this.baseDir, this.service, 'new');

    if (!fs.existsSync(tmpDir)) return 0;

    const files = fs.readdirSync(tmpDir);
    for (const file of files) {
      const srcPath = path.join(tmpDir, file);
      const destPath = path.join(newDir, file);
      fs.renameSync(srcPath, destPath);
    }

    return files.length;
  }

  /**
   * Get statistics
   */
  getStats(): { new: number; tmp: number; cur: number } {
    const countFiles = (dir: string): number => {
      const dirPath = path.join(this.baseDir, this.service, dir);
      if (!fs.existsSync(dirPath)) return 0;
      return fs.readdirSync(dirPath).length;
    };

    return {
      new: countFiles('new'),
      tmp: countFiles('tmp'),
      cur: countFiles('cur'),
    };
  }

  /**
   * List all chats in a directory
   */
  listChats(directory: 'new' | 'tmp' | 'cur'): ChatMetadata[] {
    const dirPath = path.join(this.baseDir, this.service, directory);
    if (!fs.existsSync(dirPath)) return [];

    const files = fs.readdirSync(dirPath);
    const chats: ChatMetadata[] = [];

    for (const file of files) {
      try {
        const filepath = path.join(dirPath, file);
        const content = fs.readFileSync(filepath, 'utf-8');
        const data = JSON.parse(content);

        // If it's a full export (has messages array), extract metadata
        if ('metadata' in data) {
          chats.push(data.metadata);
        } else {
          // It's just metadata
          chats.push(data);
        }
      } catch (error) {
        console.error(`Failed to parse ${file}:`, error);
      }
    }

    return chats;
  }

  /**
   * Read an existing chat export from cur/
   * Returns null if chat not found or cannot be read
   *
   * @param chatId - Chat ID to read
   * @returns ChatExport or null
   */
  readExistingChat(chatId: string): ChatExport | null {
    const curDir = path.join(this.baseDir, this.service, 'cur');
    if (!fs.existsSync(curDir)) return null;

    const sanitizedId = chatId.replace(/[/:]/g, '_');
    const files = fs.readdirSync(curDir);

    // Find the file matching this chat ID
    const file = files.find(f => {
      try {
        return this.parseFilename(f) === sanitizedId;
      } catch {
        return false;
      }
    });

    if (!file) return null;

    try {
      const filepath = path.join(curDir, file);
      const content = fs.readFileSync(filepath, 'utf-8');
      return JSON.parse(content) as ChatExport;
    } catch (error) {
      console.error(`Failed to read existing chat ${chatId}:`, error);
      return null;
    }
  }

  /**
   * Get stored message count for a chat
   * Returns null if chat not found or count not available
   *
   * @param chatId - Chat ID
   * @returns Message count or null
   */
  getStoredMessageCount(chatId: string): number | null {
    const existingChat = this.readExistingChat(chatId);
    if (!existingChat) return null;

    // Try metadata.messageCount first (new format)
    if (existingChat.metadata.messageCount !== undefined) {
      return existingChat.metadata.messageCount;
    }

    // Fall back to counting messages array
    if (existingChat.messages) {
      return existingChat.messages.length;
    }

    // Fall back to top-level messageCount (deprecated format)
    if (existingChat.messageCount !== undefined) {
      return existingChat.messageCount;
    }

    return null;
  }

  /**
   * Update an existing chat in cur/ atomically
   * This is used for incremental sync to update chats that have changed
   *
   * Implementation follows Maildir atomic update pattern:
   * 1. Write new version to tmp/
   * 2. Rename to cur/ (overwrites old version)
   *
   * @param chatExport - Updated chat export
   * @param attachmentsSourceDir - Optional directory containing downloaded attachments
   * @param canvasSourceDir - Optional directory containing canvas/artifact files
   */
  updateExistingChat(
    chatExport: ChatExport,
    attachmentsSourceDir?: string,
    canvasSourceDir?: string,
  ): void {
    const sanitizedId = chatExport.metadata.chatId.replace(/[/:]/g, '_');
    const curDir = path.join(this.baseDir, this.service, 'cur');
    const tmpDir = path.join(this.baseDir, this.service, 'tmp');

    // Find existing filename
    const files = fs.readdirSync(curDir);
    const existingFile = files.find(f => {
      try {
        return this.parseFilename(f) === sanitizedId;
      } catch {
        return false;
      }
    });

    if (!existingFile) {
      throw new Error(`Chat ${chatExport.metadata.chatId} not found in cur/`);
    }

    // Update metadata timestamps
    chatExport.metadata.lastSyncedAt = new Date().toISOString();
    chatExport.metadata.updatedAt = new Date().toISOString();
    chatExport.metadata.messageCount = chatExport.messages.length;

    // Write to tmp/ first
    const tmpPath = path.join(tmpDir, existingFile);
    fs.writeFileSync(tmpPath, JSON.stringify(chatExport, null, 2));

    // Handle attachments if provided
    if (attachmentsSourceDir && fs.existsSync(attachmentsSourceDir)) {
      const attachmentsDestDir = path.join(curDir, 'attachments', chatExport.metadata.chatId);

      // Ensure destination directory exists
      if (!fs.existsSync(attachmentsDestDir)) {
        fs.mkdirSync(attachmentsDestDir, { recursive: true });
      }

      // Move all files from source to destination
      const files = fs.readdirSync(attachmentsSourceDir);
      for (const file of files) {
        const srcPath = path.join(attachmentsSourceDir, file);
        const destPath = path.join(attachmentsDestDir, file);

        // Skip directories - only process files
        if (fs.statSync(srcPath).isDirectory()) {
          continue;
        }

        // Copy file (use rename if on same filesystem, otherwise copy)
        try {
          fs.renameSync(srcPath, destPath);
        } catch {
          // If rename fails (cross-device), fall back to copy
          fs.copyFileSync(srcPath, destPath);
          fs.unlinkSync(srcPath);
        }
      }

      // Remove source directory if empty
      try {
        fs.rmdirSync(attachmentsSourceDir);
      } catch {
        // Directory not empty or other error - ignore
      }
    }

    // Handle canvas/artifacts if provided
    if (canvasSourceDir && fs.existsSync(canvasSourceDir)) {
      const canvasDestDir = path.join(curDir, 'canvas', chatExport.metadata.chatId);

      // Ensure destination directory exists
      if (!fs.existsSync(canvasDestDir)) {
        fs.mkdirSync(canvasDestDir, { recursive: true });
      }

      // Move all files from source to destination
      const files = fs.readdirSync(canvasSourceDir);
      for (const file of files) {
        const srcPath = path.join(canvasSourceDir, file);
        const destPath = path.join(canvasDestDir, file);

        // Skip directories - only process files
        if (fs.statSync(srcPath).isDirectory()) {
          continue;
        }

        // Copy file (use rename if on same filesystem, otherwise copy)
        try {
          fs.renameSync(srcPath, destPath);
        } catch {
          // If rename fails (cross-device), fall back to copy
          fs.copyFileSync(srcPath, destPath);
          fs.unlinkSync(srcPath);
        }
      }

      // Remove source directory if empty
      try {
        fs.rmdirSync(canvasSourceDir);
      } catch {
        // Directory not empty or other error - ignore
      }
    }

    // Atomic rename: tmp/ → cur/ (overwrites old version)
    const curPath = path.join(curDir, existingFile);
    fs.renameSync(tmpPath, curPath);
  }

  /**
   * Add a chat for update (used during incremental discovery)
   * This queues an existing chat for re-download by adding it to new/
   *
   * Unlike addDiscoveredChat(), this doesn't skip if chat already exists in cur/
   * because we want to update it.
   *
   * @param metadata - Chat metadata with updated information
   */
  addChatForUpdate(metadata: ChatMetadata): void {
    const filename = this.generateFilename(metadata.chatId);
    const filepath = path.join(this.baseDir, this.service, 'new', filename);

    // Check if already queued (avoid duplicates in new/)
    if (this.isChatQueued(metadata.chatId)) {
      return;
    }

    // Write metadata stub
    fs.writeFileSync(filepath, JSON.stringify(metadata, null, 2));
  }

  /**
   * Export chat with threading support (EML format)
   *
   * This creates a per-chat subdirectory with:
   * - Individual EML files for each message (RFC 5322 format)
   * - index.json with conversation tree structure
   * - tree.txt with human-readable visualization
   *
   * Directory structure:
   * ```
   * cur/
   * └── {chatid}/
   *     ├── messages/
   *     │   ├── msg-001.eml
   *     │   ├── msg-002.eml
   *     │   └── ...
   *     ├── index.json
   *     └── tree.txt
   * ```
   *
   * This enables:
   * - Full conversation tree visualization
   * - Import to email clients (Thunderbird, Gmail, etc.)
   * - Standard threading format (RFC 5322)
   * - Preserves all message versions/edits
   *
   * @param chatExport - Chat export data
   * @param assignThreading - Whether to auto-assign threading metadata (default: true)
   * @returns Path to created directory
   */
  exportChatWithThreading(chatExport: ChatExport, assignThreading: boolean = true): string {
    const curDir = path.join(this.baseDir, this.service, 'cur');
    const sanitizedId = chatExport.metadata.chatId.replace(/[/:]/g, '_');
    const chatDir = path.join(curDir, sanitizedId);
    const messagesDir = path.join(chatDir, 'messages');

    // Ensure directories exist
    if (!fs.existsSync(messagesDir)) {
      fs.mkdirSync(messagesDir, { recursive: true });
    }

    // Assign threading metadata if not present
    let messages = chatExport.messages;
    if (assignThreading) {
      const hasThreading = messages.some(m => m.threading !== undefined);
      if (!hasThreading) {
        messages = assignThreadingMetadata(
          messages,
          chatExport.metadata.service,
          chatExport.metadata.chatId,
        );
      }
    }

    // Export each message as individual EML file
    for (let i = 0; i < messages.length; i++) {
      const message = messages[i];

      // Skip messages without threading metadata
      if (!message.threading) {
        console.warn(`Message ${i} has no threading metadata, skipping EML export`);
        continue;
      }

      // Generate EML content
      const emlContent = generateEMLContent(
        message,
        chatExport.metadata.service,
        chatExport.metadata.title,
      );

      // Extract message ID components for filename
      const messageId = message.threading.messageId;
      // Remove angle brackets and sanitize for filename
      const sanitizedMessageId = messageId.replace(/[<>@.]/g, '_');
      const emlFilename = `${sanitizedMessageId}.eml`;
      const emlPath = path.join(messagesDir, emlFilename);

      // Write EML file
      fs.writeFileSync(emlPath, emlContent, 'utf-8');
    }

    // Build conversation tree
    const updatedExport = { ...chatExport, messages };
    const tree = buildConversationTree(updatedExport);

    // Export tree index as JSON
    const indexPath = path.join(chatDir, 'index.json');
    const indexData = {
      chatId: tree.chatId,
      service: tree.service,
      title: chatExport.metadata.title,
      rootMessages: tree.rootMessages,
      threads: Object.fromEntries(tree.threads), // Convert Map to plain object
      exportedAt: new Date().toISOString(),
      messageCount: messages.length,
    };
    fs.writeFileSync(indexPath, JSON.stringify(indexData, null, 2), 'utf-8');

    // Export human-readable tree visualization
    const treePath = path.join(chatDir, 'tree.txt');
    const treeText = generateTreeVisualization(updatedExport, tree);
    fs.writeFileSync(treePath, treeText, 'utf-8');

    return chatDir;
  }

  /**
   * Check if chat has threading export (per-chat directory exists)
   *
   * @param chatId - Chat ID to check
   * @returns True if chat has threading export
   */
  hasThreadingExport(chatId: string): boolean {
    const curDir = path.join(this.baseDir, this.service, 'cur');
    const sanitizedId = chatId.replace(/[/:]/g, '_');
    const chatDir = path.join(curDir, sanitizedId);

    return fs.existsSync(chatDir) && fs.statSync(chatDir).isDirectory();
  }

  /**
   * Read threading export for a chat
   *
   * @param chatId - Chat ID to read
   * @returns Thread index data or null if not found
   */
  readThreadingExport(chatId: string): {
    chatId: string;
    service: string;
    title: string;
    rootMessages: string[];
    threads: Record<string, any>;
    exportedAt: string;
    messageCount: number;
  } | null {
    const curDir = path.join(this.baseDir, this.service, 'cur');
    const sanitizedId = chatId.replace(/[/:]/g, '_');
    const indexPath = path.join(curDir, sanitizedId, 'index.json');

    if (!fs.existsSync(indexPath)) {
      return null;
    }

    try {
      const content = fs.readFileSync(indexPath, 'utf-8');
      return JSON.parse(content);
    } catch (error) {
      console.error(`Failed to read threading export for ${chatId}:`, error);
      return null;
    }
  }
}

// =============================================================================
// Export Class
// =============================================================================

export { ChatMaildir };
