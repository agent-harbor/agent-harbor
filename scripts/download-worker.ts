/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * Download Worker - Parallel chat download worker thread
 *
 * This module implements a worker thread that can download chats in parallel.
 * Workers coordinate through the Maildir atomic operations to ensure no conflicts.
 *
 * Architecture:
 * - Main thread spawns N workers based on --workers parameter
 * - Each worker has its own browser context for isolation
 * - Workers claim chats atomically from Maildir (new/ → tmp/)
 * - Workers complete or fail downloads atomically (tmp/ → cur/ or tmp/ → new/)
 * - Main thread aggregates progress and manages worker lifecycle
 *
 * Thread Safety:
 * - Maildir operations use filesystem atomic operations (rename)
 * - Multiple workers can safely claim different chats concurrently
 * - No shared memory between workers (message passing only)
 */

import { parentPort, workerData } from 'node:worker_threads';
import type { BrowserContext, Page } from 'playwright';
import * as fs from 'fs';
import * as path from 'path';
import * as os from 'os';

// Import interfaces and adapters
import type {
  IChatServiceAdapter,
  ChatMetadata,
  ChatMessage,
  ChatExport,
} from './chat-export-interfaces.js';
import { ChatGPTAdapter } from './extractors/chatgpt-adapter.js';
import { ClaudeAdapter } from './extractors/claude-adapter.js';
import { GeminiAdapter } from './extractors/gemini-adapter.js';
import { GrokAdapter } from './extractors/grok-adapter.js';
import { DeepSeekAdapter } from './extractors/deepseek-adapter.js';
import { KimiAdapter } from './extractors/kimi-adapter.js';
import { ChatZAIAdapter } from './extractors/chatzai-adapter.js';
import { extractThread } from './thread-extractor.js';
import { BrowserLauncher } from './browser-launcher.js';

// =============================================================================
// Worker Configuration
// =============================================================================

/**
 * Configuration passed from main thread to worker
 */
interface WorkerConfig {
  workerId: number; // Unique worker ID (0-based)
  service: string; // Service name (chatgpt, claude, etc.)
  exportsBase: string; // Base directory for Maildir
  profilesBase: string; // Base directory for browser profiles
  profileName: string; // Browser profile name
}

/**
 * Message sent from worker to main thread
 */
interface WorkerMessage {
  type: 'ready' | 'progress' | 'complete' | 'error' | 'done';
  workerId: number;
  chatId?: string;
  title?: string;
  messageCount?: number;
  error?: string;
}

// =============================================================================
// Maildir Operations (Worker-side)
// =============================================================================

/**
 * Worker-side Maildir interface
 * Uses filesystem atomic operations for thread-safe coordination
 */
class WorkerMaildir {
  private baseDir: string;
  private service: string;

  constructor(baseDir: string, service: string) {
    this.baseDir = baseDir;
    this.service = service;
  }

  /**
   * Atomically claim a chat for download (new/ → tmp/)
   * Returns null if no chats available or another worker claimed it first
   */
  claimChatForDownload(): { filename: string; metadata: ChatMetadata } | null {
    const newDir = path.join(this.baseDir, this.service, 'new');
    const tmpDir = path.join(this.baseDir, this.service, 'tmp');

    if (!fs.existsSync(newDir)) return null;

    const files = fs.readdirSync(newDir);
    if (files.length === 0) return null;

    // Try to claim the first available chat
    // If another worker claims it first, the rename will fail
    for (const filename of files) {
      const srcPath = path.join(newDir, filename);
      const destPath = path.join(tmpDir, filename);

      try {
        // Read metadata before moving
        const metadata = JSON.parse(fs.readFileSync(srcPath, 'utf-8')) as ChatMetadata;

        // Atomic move (new/ → tmp/)
        // This will fail if another worker already claimed it
        fs.renameSync(srcPath, destPath);

        return { filename, metadata };
      } catch {
        // Another worker claimed this chat, try next one
        // Or file was deleted/moved by another process
        continue;
      }
    }

    // No chats available
    return null;
  }

  /**
   * Atomically complete a chat download (tmp/ → cur/)
   *
   * @param filename - Filename in tmp/
   * @param chatExport - Chat export data
   * @param attachmentsSourceDir - Optional directory containing downloaded attachments
   */
  completeChatDownload(
    filename: string,
    chatExport: ChatExport,
    attachmentsSourceDir?: string,
  ): void {
    const tmpPath = path.join(this.baseDir, this.service, 'tmp', filename);
    const curPath = path.join(this.baseDir, this.service, 'cur', filename);
    const curDir = path.join(this.baseDir, this.service, 'cur');

    // Write the full export to tmp/ first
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

    // Atomic move (tmp/ → cur/)
    fs.renameSync(tmpPath, curPath);
  }

  /**
   * Atomically fail a chat download (tmp/ → new/)
   * Returns chat to queue for retry
   */
  failChatDownload(filename: string): void {
    const tmpPath = path.join(this.baseDir, this.service, 'tmp', filename);
    const newPath = path.join(this.baseDir, this.service, 'new', filename);

    if (fs.existsSync(tmpPath)) {
      // Atomic move (tmp/ → new/)
      fs.renameSync(tmpPath, newPath);
    }
  }
}

// =============================================================================
// Browser Automation (Worker-side)
// =============================================================================

/**
 * Configure compositor for headless mode
 * Same as main thread but worker-specific
 */
/**
 * Launch browser context for this worker using BrowserLauncher
 * Each worker gets its own isolated browser context
 */
async function launchBrowserContext(config: WorkerConfig): Promise<BrowserContext> {
  return BrowserLauncher.launch({
    profileName: config.profileName,
    headless: true,
  });
}

// =============================================================================
// Chat Download Logic (Worker-side)
// =============================================================================

/**
 * Download a single chat with attachments
 * This is the core download logic extracted from the main thread
 *
 * @param page - Playwright page
 * @param adapter - Service adapter
 * @param metadata - Chat metadata
 * @param attachmentsDir - Directory to store attachments (if any)
 * @param exportsBase - Base directory for exports (for research documents)
 * @returns Array of messages with attachment metadata
 */
/**
 * Download a single chat using the unified thread extractor
 * Worker-specific version that reuses the page and context
 */
async function downloadChat(
  page: Page,
  adapter: IChatServiceAdapter,
  metadata: ChatMetadata,
  _attachmentsDir?: string,
  exportsBase?: string,
): Promise<ChatMessage[]> {
  // Get the browser context from the page
  const context = page.context();

  // Use extractThread() with the existing page and context
  // This ensures all content types are extracted: messages, canvas, research, attachments
  const result = await extractThread(adapter.config.name.toLowerCase(), metadata.url, {
    page, // Reuse existing page (worker owns this page)
    browserContext: context, // Reuse existing context
    outputDir: exportsBase || './chat-exports',
    extractCanvas: true, // CRITICAL: Canvas extraction now enabled in workers!
    extractResearch: true,
    extractAttachments: true,
  });

  // Return messages (with canvas, research, and attachments embedded)
  return result.messages;
}

// =============================================================================
// Worker Main Loop
// =============================================================================

/**
 * Main worker function
 * Runs in a separate thread and processes chats from the Maildir queue
 */
async function workerMain(config: WorkerConfig): Promise<void> {
  const { workerId, service, exportsBase } = config;

  // Initialize adapter registry
  const adapters: Record<string, IChatServiceAdapter> = {
    chatgpt: new ChatGPTAdapter(),
    claude: new ClaudeAdapter(),
    gemini: new GeminiAdapter(),
    grok: new GrokAdapter(),
    deepseek: new DeepSeekAdapter(),
    kimi: new KimiAdapter(),
    chatzai: new ChatZAIAdapter(),
  };

  const adapter = adapters[service.toLowerCase()];
  if (!adapter) {
    throw new Error(`Unknown service: ${service}`);
  }

  // Initialize Maildir
  const maildir = new WorkerMaildir(exportsBase, service);

  // Notify main thread that worker is ready
  parentPort?.postMessage({
    type: 'ready',
    workerId,
  } as WorkerMessage);

  // Launch browser context (one per worker)
  const context = await launchBrowserContext(config);
  const page = await context.newPage();

  try {
    // Process chats until queue is empty
    while (true) {
      // Atomically claim a chat (thread-safe)
      const claimed = maildir.claimChatForDownload();
      if (!claimed) {
        // No more chats available
        break;
      }

      const { filename, metadata } = claimed;

      // Notify main thread of progress
      parentPort?.postMessage({
        type: 'progress',
        workerId,
        chatId: metadata.chatId,
        title: metadata.title,
      } as WorkerMessage);

      try {
        // Create temporary directory for attachments
        const tmpAttachmentsDir = path.join(
          os.tmpdir(),
          `chat-attachments-${workerId}-${metadata.chatId}`,
        );
        if (!fs.existsSync(tmpAttachmentsDir)) {
          fs.mkdirSync(tmpAttachmentsDir, { recursive: true });
        }

        // Download chat messages with attachments and research documents
        const messages = await downloadChat(
          page,
          adapter,
          metadata,
          tmpAttachmentsDir,
          exportsBase,
        );

        // Create chat export
        const chatExport: ChatExport = {
          metadata,
          messages,
          exportedAt: new Date().toISOString(),
          messageCount: messages.length,
        };

        // Atomically complete download (tmp/ → cur/)
        // This will move attachments from temp dir to final location
        maildir.completeChatDownload(filename, chatExport, tmpAttachmentsDir);

        // Clean up temp attachments directory
        try {
          if (fs.existsSync(tmpAttachmentsDir)) {
            fs.rmSync(tmpAttachmentsDir, { recursive: true, force: true });
          }
        } catch {
          // Ignore cleanup errors
        }

        // Notify main thread of completion
        parentPort?.postMessage({
          type: 'complete',
          workerId,
          chatId: metadata.chatId,
          title: metadata.title,
          messageCount: messages.length,
        } as WorkerMessage);
      } catch (error) {
        // Download failed, return chat to queue
        maildir.failChatDownload(filename);

        // Clean up temp attachments directory on error
        const tmpAttachmentsDir = path.join(
          os.tmpdir(),
          `chat-attachments-${workerId}-${metadata.chatId}`,
        );
        try {
          if (fs.existsSync(tmpAttachmentsDir)) {
            fs.rmSync(tmpAttachmentsDir, { recursive: true, force: true });
          }
        } catch {
          // Ignore cleanup errors
        }

        // Notify main thread of error
        parentPort?.postMessage({
          type: 'error',
          workerId,
          chatId: metadata.chatId,
          title: metadata.title,
          error: error instanceof Error ? error.message : String(error),
        } as WorkerMessage);
      }
    }

    // Notify main thread that worker is done
    parentPort?.postMessage({
      type: 'done',
      workerId,
    } as WorkerMessage);
  } finally {
    // Clean up browser context
    await context.close();
  }
}

// =============================================================================
// Worker Entry Point
// =============================================================================

// Only run if we're in a worker thread
if (parentPort && workerData) {
  const config = workerData as WorkerConfig;

  workerMain(config).catch(error => {
    // Send fatal error to main thread
    parentPort?.postMessage({
      type: 'error',
      workerId: config.workerId,
      error: error instanceof Error ? error.message : String(error),
    } as WorkerMessage);

    // Exit with error code
    process.exit(1);
  });
}

// Export types for main thread
export type { WorkerConfig, WorkerMessage };
