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
import { chromium, BrowserContext, Page } from 'playwright';
import { execSync } from 'child_process';

// =============================================================================
// Types
// =============================================================================

interface ChatMetadata {
  chatId: string;
  url: string;
  title: string;
  service: string;
  discoveredAt: string;
}

interface ChatMessage {
  role: 'user' | 'assistant';
  content: string;
  timestamp?: string;
}

interface ChatExport {
  metadata: ChatMetadata;
  messages: ChatMessage[];
}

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
   */
  completeChatDownload(filename: string, chatExport: ChatExport): void {
    const tmpPath = path.join(this.baseDir, this.service, 'tmp', filename);
    const curPath = path.join(this.baseDir, this.service, 'cur', filename);

    // Write full export to tmp/
    fs.writeFileSync(tmpPath, JSON.stringify(chatExport, null, 2));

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
}

// =============================================================================
// Export Functions
// =============================================================================

export { ChatMaildir, ChatMetadata, ChatMessage, ChatExport };
