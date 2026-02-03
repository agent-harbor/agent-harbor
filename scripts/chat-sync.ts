#!/usr/bin/env npx ts-node --esm
/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * Chat Sync - Maildir-based chat export and synchronization
 *
 * Commands:
 *   discover <service> [--profile <name>] [--incremental]  List all chats and add to new/
 *   download <service> [--profile <name>] [--workers N]    Download chats from new/ to cur/
 *   sync <service> [--profile <name>] [--incremental] [--workers N]  Discover + download in one go
 *   resume <service>                    Move interrupted downloads (tmp/) back to new/
 *   stats <service>                     Show Maildir statistics
 *   migrate <service> [options]         Migrate legacy exports to Maildir format
 *
 * Options:
 *   --profile <name>    Use specific browser profile (default: from AGENT_BROWSER_PROFILE or "default")
 *   --incremental       Only discover new/updated chats
 *   --workers N         Number of parallel download workers
 *
 * Examples:
 *   npx ts-node scripts/chat-sync.ts discover chatgpt
 *   npx ts-node scripts/chat-sync.ts discover chatgpt --incremental
 *   npx ts-node scripts/chat-sync.ts download chatgpt --profile zahary --workers 3
 *   npx ts-node scripts/chat-sync.ts sync gemini --profile metacraft
 *   npx ts-node scripts/chat-sync.ts sync gemini --incremental --workers 2
 *   npx ts-node scripts/chat-sync.ts sync deepseek
 *   npx ts-node scripts/chat-sync.ts resume grok
 *   npx ts-node scripts/chat-sync.ts stats claude
 *   npx ts-node scripts/chat-sync.ts migrate chatgpt --dry-run
 *   npx ts-node scripts/chat-sync.ts migrate claude --remove-legacy
 */

import { chromium, type BrowserContext, type Page } from 'playwright';
import * as fs from 'fs';
import * as path from 'path';
import * as os from 'os';
import { execSync } from 'child_process';
import { Worker } from 'node:worker_threads';
import { fileURLToPath } from 'node:url';

// Import interfaces and adapters
import type { IChatServiceAdapter, AttachmentMetadata } from './chat-export-interfaces.js';
import { ChatGPTAdapter } from './extractors/chatgpt-adapter.js';
import { ClaudeAdapter } from './extractors/claude-adapter.js';
import { GeminiAdapter } from './extractors/gemini-adapter.js';
import { GrokAdapter } from './extractors/grok-adapter.js';
import { DeepSeekAdapter } from './extractors/deepseek-adapter.js';
import { KimiAdapter } from './extractors/kimi-adapter.js';
import { ChatZAIAdapter } from './extractors/chatzai-adapter.js';
import type { WorkerConfig, WorkerMessage } from './download-worker.js';
import {
  migrateLegacyExports,
  printMigrationSummary,
  type MigrationOptions,
} from './migrate-legacy-exports.js';
import { FileDownloader } from './file-downloader.js';
import { ResearchExtractor } from './research-extractor.js';
import {
  getProfilesBaseDir,
  parseProfileFromArgs,
  getProfilePath,
} from './agent-browser-profiles.js';

// =============================================================================
// Types
// =============================================================================

interface ChatMetadata {
  chatId: string;
  url: string;
  title: string;
  service: string;
  discoveredAt: string;
  lastSyncedAt?: string; // ISO timestamp of last successful sync (for incremental updates)
  messageCount?: number; // Number of messages in the chat (for change detection)
  updatedAt?: string; // ISO timestamp of last update (if different from discoveredAt)
}

interface ChatMessage {
  role: 'user' | 'assistant';
  content: string;
  timestamp?: string;
}

interface ChatExport {
  metadata: ChatMetadata;
  messages: ChatMessage[];
  exportedAt?: string; // ISO timestamp when export completed (deprecated - use metadata.lastSyncedAt)
  messageCount?: number; // Number of messages (deprecated - use metadata.messageCount)
}

// =============================================================================
// ChatMaildir - Core Maildir implementation
// =============================================================================

class ChatMaildir {
  private baseDir: string;
  private service: string;

  constructor(baseDir: string, service: string) {
    this.baseDir = baseDir;
    this.service = service;
    this.ensureDirectories();
  }

  private ensureDirectories(): void {
    const servicePath = path.join(this.baseDir, this.service);
    for (const dir of ['tmp', 'new', 'cur']) {
      const dirPath = path.join(servicePath, dir);
      if (!fs.existsSync(dirPath)) {
        fs.mkdirSync(dirPath, { recursive: true });
      }
    }
  }

  private generateFilename(chatId: string): string {
    const timestamp = Date.now();
    const sanitizedId = chatId.replace(/[/:]/g, '_');
    return `${timestamp}.${sanitizedId}.${this.service}`;
  }

  private parseFilename(filename: string): string {
    const parts = filename.split('.');
    if (parts.length < 3) {
      throw new Error(`Invalid filename format: ${filename}`);
    }
    return parts[1];
  }

  addDiscoveredChat(metadata: ChatMetadata): void {
    const filename = this.generateFilename(metadata.chatId);
    const filepath = path.join(this.baseDir, this.service, 'new', filename);

    if (this.isChatDownloaded(metadata.chatId) || this.isChatQueued(metadata.chatId)) {
      return;
    }

    fs.writeFileSync(filepath, JSON.stringify(metadata, null, 2));
  }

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

  claimChatForDownload(): { filename: string; metadata: ChatMetadata } | null {
    const newDir = path.join(this.baseDir, this.service, 'new');
    const tmpDir = path.join(this.baseDir, this.service, 'tmp');

    if (!fs.existsSync(newDir)) return null;

    const files = fs.readdirSync(newDir);
    if (files.length === 0) return null;

    const filename = files[0];
    const srcPath = path.join(newDir, filename);
    const destPath = path.join(tmpDir, filename);

    const metadata = JSON.parse(fs.readFileSync(srcPath, 'utf-8')) as ChatMetadata;
    fs.renameSync(srcPath, destPath);

    return { filename, metadata };
  }

  completeChatDownload(
    filename: string,
    chatExport: ChatExport,
    attachmentsSourceDir?: string,
  ): void {
    const tmpPath = path.join(this.baseDir, this.service, 'tmp', filename);
    const curPath = path.join(this.baseDir, this.service, 'cur', filename);
    const curDir = path.join(this.baseDir, this.service, 'cur');

    // Populate metadata fields for incremental sync
    chatExport.metadata.lastSyncedAt = new Date().toISOString();
    chatExport.metadata.messageCount = chatExport.messages.length;

    if (!chatExport.metadata.updatedAt) {
      chatExport.metadata.updatedAt = chatExport.metadata.discoveredAt;
    }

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

    fs.renameSync(tmpPath, curPath);
  }

  failChatDownload(filename: string): void {
    const tmpPath = path.join(this.baseDir, this.service, 'tmp', filename);
    const newPath = path.join(this.baseDir, this.service, 'new', filename);

    if (fs.existsSync(tmpPath)) {
      fs.renameSync(tmpPath, newPath);
    }
  }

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

        if ('metadata' in data) {
          chats.push(data.metadata);
        } else {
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
   */
  readExistingChat(chatId: string): ChatExport | null {
    const curDir = path.join(this.baseDir, this.service, 'cur');
    if (!fs.existsSync(curDir)) return null;

    const sanitizedId = chatId.replace(/[/:]/g, '_');
    const files = fs.readdirSync(curDir);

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
   */
  getStoredMessageCount(chatId: string): number | null {
    const existingChat = this.readExistingChat(chatId);
    if (!existingChat) return null;

    if (existingChat.metadata.messageCount !== undefined) {
      return existingChat.metadata.messageCount;
    }

    if (existingChat.messages) {
      return existingChat.messages.length;
    }

    if (existingChat.messageCount !== undefined) {
      return existingChat.messageCount;
    }

    return null;
  }

  /**
   * Update an existing chat in cur/ atomically
   */
  updateExistingChat(chatExport: ChatExport, attachmentsSourceDir?: string): void {
    const sanitizedId = chatExport.metadata.chatId.replace(/[/:]/g, '_');
    const curDir = path.join(this.baseDir, this.service, 'cur');
    const tmpDir = path.join(this.baseDir, this.service, 'tmp');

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

    chatExport.metadata.lastSyncedAt = new Date().toISOString();
    chatExport.metadata.updatedAt = new Date().toISOString();
    chatExport.metadata.messageCount = chatExport.messages.length;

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

    const curPath = path.join(curDir, existingFile);
    fs.renameSync(tmpPath, curPath);
  }

  /**
   * Add a chat for update (used during incremental discovery)
   */
  addChatForUpdate(metadata: ChatMetadata): void {
    const filename = this.generateFilename(metadata.chatId);
    const filepath = path.join(this.baseDir, this.service, 'new', filename);

    if (this.isChatQueued(metadata.chatId)) {
      return;
    }

    fs.writeFileSync(filepath, JSON.stringify(metadata, null, 2));
  }
}

// =============================================================================
// Configuration
// =============================================================================

const PROFILES_BASE = getProfilesBaseDir();
// Parse profile from command line args (--profile <name>)
const DEFAULT_PROFILE = parseProfileFromArgs();
const EXPORTS_BASE = './chat-exports';

// Adapter registry - maps service names to their adapters
const adapters: Record<string, IChatServiceAdapter> = {
  chatgpt: new ChatGPTAdapter(),
  claude: new ClaudeAdapter(),
  gemini: new GeminiAdapter(),
  grok: new GrokAdapter(),
  deepseek: new DeepSeekAdapter(),
  kimi: new KimiAdapter(),
  chatzai: new ChatZAIAdapter(),
};

// =============================================================================
// Browser Automation Helpers
// =============================================================================

function configurePersistentCompositor(): void {
  // Auto-detect compositor (same as download-chats.ts)
  if (process.env.WAYLAND_DISPLAY && !process.env.QT_QPA_PLATFORM) {
    const output = execSync('ls -t /run/user/*/wayland-* 2>/dev/null || true', {
      encoding: 'utf-8',
    }).trim();
    const sockets = output.split('\n').filter(s => s.includes('wayland-'));

    if (sockets.length > 0) {
      const match = sockets[0].match(/wayland-(\d+)/);
      if (match) {
        console.log(`[chat-sync] Auto-detected persistent compositor: wayland-${match[1]}`);
      }
    }
  }
}

async function launchBrowser(service: string): Promise<BrowserContext> {
  configurePersistentCompositor();

  const profilePath = getProfilePath();

  if (!fs.existsSync(profilePath)) {
    throw new Error(`Profile directory not found: ${profilePath}`);
  }

  const chromiumPath =
    process.env.CHROMIUM_PATH || execSync('which chromium', { encoding: 'utf-8' }).trim();

  console.log(`Launching browser for ${service}...`);

  return chromium.launchPersistentContext(profilePath, {
    headless: true,
    executablePath: chromiumPath,
    timeout: 60000,
    args: [
      '--disable-blink-features=AutomationControlled',
      '--disable-features=AutomationControlled',
      '--no-first-run',
      '--disable-infobars',
    ],
    ignoreDefaultArgs: ['--enable-automation'],
    viewport: { width: 1280, height: 720 },
  });
}

// =============================================================================
// Discovery - List all chats and add to new/
// =============================================================================

/**
 * Discover chats from a service
 *
 * Modes:
 * - Full mode (incremental=false): Discover all chats, skip those already in cur/
 * - Incremental mode (incremental=true): Discover all chats, detect changes in existing ones
 *
 * In incremental mode:
 * - New chats: Add to new/ for download
 * - Existing chats: Compare message counts, queue for update if different
 * - Unchanged chats: Skip
 *
 * @param service - Service name
 * @param incremental - Enable incremental sync mode
 */
async function discoverChats(service: string, incremental: boolean = false): Promise<void> {
  const adapter = adapters[service.toLowerCase()];
  if (!adapter) {
    console.error(`Unknown service: ${service}`);
    console.log(`Available: ${Object.keys(adapters).join(', ')}`);
    process.exit(1);
  }

  const maildir = new ChatMaildir(EXPORTS_BASE, service);
  const context = await launchBrowser(service);
  const page = await context.newPage();

  try {
    // Use adapter to list chats
    const chats = await adapter.listChats(page);
    console.log(`Found ${chats.length} chats`);

    if (!incremental) {
      // Full mode: Add all chats (skips those already in cur/)
      let added = 0;
      for (const chat of chats) {
        maildir.addDiscoveredChat(chat);
        added++;
      }

      const stats = maildir.getStats();
      console.log(`\nAdded ${added} new chats`);
      console.log(`Maildir stats: new=${stats.new} tmp=${stats.tmp} cur=${stats.cur}`);
    } else {
      // Incremental mode: Check existing chats for changes
      console.log('Running incremental discovery...');

      let newChats = 0;
      let updatedChats = 0;
      let unchangedChats = 0;
      let skippedChats = 0;

      for (const chat of chats) {
        // Check if chat already exists in cur/
        const isDownloaded = maildir.isChatDownloaded(chat.chatId);

        if (!isDownloaded) {
          // New chat: Add to queue
          maildir.addDiscoveredChat(chat);
          newChats++;
          continue;
        }

        // Existing chat: Check if it has changed
        const storedCount = maildir.getStoredMessageCount(chat.chatId);

        // If we have message count from discovery (from chat.messageCount),
        // use it to detect changes. Otherwise, we need to fetch it.
        let currentCount: number | null = chat.messageCount ?? null;

        if (currentCount === null && adapter.getQuickMetadata) {
          // Adapter supports quick metadata fetch - use it
          console.log(`  Checking ${chat.title}...`);
          try {
            await page.goto(chat.url, { waitUntil: 'networkidle', timeout: 60000 });
            const updatedMetadata = await adapter.getQuickMetadata(page, chat);
            currentCount = updatedMetadata.messageCount ?? null;
          } catch (error) {
            console.error(`  Failed to fetch metadata for ${chat.title}: ${error}`);
            skippedChats++;
            continue;
          }
        }

        if (currentCount === null || storedCount === null) {
          // Cannot determine if changed - skip
          // This happens if:
          // - Service doesn't expose message count in UI
          // - Adapter doesn't implement getQuickMetadata
          // - Existing export is old format without messageCount
          unchangedChats++;
          continue;
        }

        if (currentCount !== storedCount) {
          // Message count changed - queue for update
          console.log(
            `  Update detected: ${chat.title} (${storedCount} → ${currentCount} messages)`,
          );
          maildir.addChatForUpdate(chat);
          updatedChats++;
        } else {
          // No change
          unchangedChats++;
        }
      }

      const stats = maildir.getStats();
      console.log(`\n=== Incremental Discovery Summary ===`);
      console.log(`New chats: ${newChats}`);
      console.log(`Updated chats: ${updatedChats}`);
      console.log(`Unchanged chats: ${unchangedChats}`);
      console.log(`Skipped chats: ${skippedChats}`);
      console.log(`Maildir stats: new=${stats.new} tmp=${stats.tmp} cur=${stats.cur}`);
    }
  } finally {
    await context.close();
  }
}

// =============================================================================
// Download - Process chats from new/ to cur/
// =============================================================================

async function downloadChat(
  page: Page,
  adapter: IChatServiceAdapter,
  metadata: ChatMetadata,
  attachmentsDir?: string,
): Promise<ChatMessage[]> {
  console.log(`  Downloading messages for ${metadata.chatId}...`);

  // Navigate to chat - use domcontentloaded for Gemini, networkidle for others
  const waitUntil = adapter.config.name === 'Gemini' ? 'domcontentloaded' : 'networkidle';
  await page.goto(metadata.url, { waitUntil, timeout: 60000 });

  // Use adapter to load and extract all messages with scrolling support
  // This ensures all messages are loaded before extraction (handles lazy loading)
  const messages = await adapter.loadAndExtractMessages(page, metadata);

  // Extract and download attachments if adapter supports it
  if (adapter.extractAttachments && attachmentsDir) {
    const downloader = new FileDownloader(page);

    // Re-locate message elements to extract attachments
    // The exact selector varies by service, so we use the adapter's config
    const messageElements = await page.locator('[data-message-author-role]').all();

    for (let i = 0; i < Math.min(messages.length, messageElements.length); i++) {
      const message = messages[i];
      const messageElement = messageElements[i];

      try {
        // Extract attachment metadata from message element
        const attachmentInfos = await adapter.extractAttachments(
          page,
          messageElement,
          metadata.chatId,
        );

        if (attachmentInfos.length > 0) {
          // Download attachments
          const downloadedAttachments: AttachmentMetadata[] = [];

          for (const attachmentInfo of attachmentInfos) {
            try {
              const attachmentMetadata = await downloader.downloadAttachment(
                attachmentInfo.url,
                attachmentsDir,
                attachmentInfo.filename,
              );
              downloadedAttachments.push(attachmentMetadata);
            } catch (error) {
              // Log error but continue with other attachments
              console.error(
                `    Failed to download attachment ${attachmentInfo.filename}: ${error}`,
              );
              // Store metadata even if download failed
              downloadedAttachments.push(attachmentInfo);
            }
          }

          // Add attachments to message
          message.attachments = downloadedAttachments;
        }
      } catch (error) {
        // Log error but continue with other messages
        console.error(`    Failed to extract attachments for message ${i}: ${error}`);
      }
    }
  }

  // Extract and save research documents if adapter supports it
  if (adapter.extractResearchDocument) {
    // Re-locate message elements to extract research
    const messageElements = await page.locator('[data-message-author-role="assistant"]').all();

    for (let i = 0; i < Math.min(messages.length, messageElements.length); i++) {
      const message = messages[i];
      const messageElement = messageElements[i];

      // Only check assistant messages for research documents
      if (message.role !== 'assistant') {
        continue;
      }

      try {
        // Extract research document metadata from message element
        const research = await adapter.extractResearchDocument(
          page,
          messageElement,
          metadata.chatId,
        );

        if (research) {
          console.log(`    Found research document: "${research.title}"`);

          // Get next available index
          const index = await ResearchExtractor.getNextIndex(
            metadata.chatId,
            adapter.config.name.toLowerCase(),
            EXPORTS_BASE,
          );

          // Save research document
          await ResearchExtractor.saveResearchDocument(
            research,
            metadata.chatId,
            adapter.config.name.toLowerCase(),
            EXPORTS_BASE,
            index,
          );

          // Create reference and add to message
          message.research = ResearchExtractor.toReference(
            research,
            metadata.chatId,
            adapter.config.name.toLowerCase(),
            index,
          );
        }
      } catch (error) {
        // Log error but continue with other messages
        console.error(`    Failed to extract research document for message ${i}: ${error}`);
      }
    }
  }

  return messages;
}

/**
 * Download chats using parallel workers
 * This is the new implementation that uses worker threads for parallel downloads
 */
async function downloadChatsParallel(service: string, numWorkers: number): Promise<void> {
  const adapter = adapters[service.toLowerCase()];
  if (!adapter) {
    console.error(`Unknown service: ${service}`);
    console.log(`Available: ${Object.keys(adapters).join(', ')}`);
    process.exit(1);
  }

  const maildir = new ChatMaildir(EXPORTS_BASE, service);
  const stats = maildir.getStats();

  console.log(`Starting parallel download for ${service} with ${numWorkers} workers`);
  console.log(`Maildir stats: new=${stats.new} tmp=${stats.tmp} cur=${stats.cur}`);

  if (stats.new === 0) {
    console.log('No chats to download. Run "discover" first.');
    return;
  }

  // Cap workers at reasonable limits
  const maxWorkers = Math.min(numWorkers, 8, stats.new);
  console.log(`Spawning ${maxWorkers} workers...`);

  // Get the worker script path
  const __filename = fileURLToPath(import.meta.url);
  const __dirname = path.dirname(__filename);
  const workerPath = path.join(__dirname, 'download-worker.js');

  // Check if worker script exists (compiled to .js)
  if (!fs.existsSync(workerPath)) {
    console.error(`Worker script not found: ${workerPath}`);
    console.error('Please compile TypeScript first: npx tsc');
    process.exit(1);
  }

  // Progress tracking
  const workerStats = new Map<number, { processed: number; failed: number }>();
  let totalProcessed = 0;
  let totalFailed = 0;
  const startTime = Date.now();

  // Spawn workers
  const workers: Worker[] = [];
  const workerPromises: Promise<void>[] = [];

  for (let i = 0; i < maxWorkers; i++) {
    const config: WorkerConfig = {
      workerId: i,
      service,
      exportsBase: EXPORTS_BASE,
      profilesBase: PROFILES_BASE,
      profileName: DEFAULT_PROFILE,
    };

    const worker = new Worker(workerPath, {
      workerData: config,
    });

    workerStats.set(i, { processed: 0, failed: 0 });
    workers.push(worker);

    // Create promise for worker completion
    const workerPromise = new Promise<void>((resolve, reject) => {
      worker.on('message', (message: WorkerMessage) => {
        const stats = workerStats.get(message.workerId)!;

        switch (message.type) {
          case 'ready':
            console.log(`  Worker ${message.workerId} ready`);
            break;

          case 'progress':
            console.log(
              `[Worker ${message.workerId}] Downloading: ${message.title} (${message.chatId})`,
            );
            break;

          case 'complete':
            stats.processed++;
            totalProcessed++;
            console.log(
              `[Worker ${message.workerId}] ✓ Completed: ${message.title} (${message.messageCount} messages)`,
            );
            break;

          case 'error':
            stats.failed++;
            totalFailed++;
            console.error(
              `[Worker ${message.workerId}] ✗ Failed: ${message.title} - ${message.error}`,
            );
            break;

          case 'done':
            console.log(
              `[Worker ${message.workerId}] Done (processed: ${stats.processed}, failed: ${stats.failed})`,
            );
            resolve();
            break;
        }
      });

      worker.on('error', error => {
        console.error(`[Worker ${i}] Fatal error: ${error.message}`);
        reject(error);
      });

      worker.on('exit', code => {
        if (code !== 0) {
          reject(new Error(`Worker ${i} exited with code ${code}`));
        }
      });
    });

    workerPromises.push(workerPromise);
  }

  // Wait for all workers to complete
  try {
    await Promise.all(workerPromises);

    const duration = ((Date.now() - startTime) / 1000).toFixed(1);
    const finalStats = maildir.getStats();

    console.log('\n=== Download Summary ===');
    console.log(`Duration: ${duration}s`);
    console.log(`Total processed: ${totalProcessed}`);
    console.log(`Total failed: ${totalFailed}`);
    console.log(`Final stats: new=${finalStats.new} tmp=${finalStats.tmp} cur=${finalStats.cur}`);

    // Show per-worker stats
    console.log('\nPer-worker statistics:');
    for (const [workerId, stats] of workerStats.entries()) {
      console.log(`  Worker ${workerId}: ${stats.processed} completed, ${stats.failed} failed`);
    }
  } catch (error) {
    console.error('Worker pool error:', error);

    // Terminate all workers on error
    for (const worker of workers) {
      await worker.terminate();
    }

    throw error;
  }
}

/**
 * Download chats using single-threaded mode
 * This is the legacy implementation, kept for backward compatibility
 */
async function downloadChatsSingle(service: string): Promise<void> {
  const adapter = adapters[service.toLowerCase()];
  if (!adapter) {
    console.error(`Unknown service: ${service}`);
    console.log(`Available: ${Object.keys(adapters).join(', ')}`);
    process.exit(1);
  }

  const maildir = new ChatMaildir(EXPORTS_BASE, service);
  const stats = maildir.getStats();

  console.log(`Starting single-threaded download for ${service}`);
  console.log(`Maildir stats: new=${stats.new} tmp=${stats.tmp} cur=${stats.cur}`);

  if (stats.new === 0) {
    console.log('No chats to download. Run "discover" first.');
    return;
  }

  const context = await launchBrowser(service);
  const page = await context.newPage();

  let processed = 0;
  let updated = 0;
  let newDownloads = 0;

  try {
    while (true) {
      const claimed = maildir.claimChatForDownload();
      if (!claimed) break;

      processed++;
      const isUpdate = maildir.isChatDownloaded(claimed.metadata.chatId);
      console.log(
        `[${processed}/${stats.new}] ${claimed.metadata.title}${isUpdate ? ' (update)' : ''}`,
      );

      // Create temporary directory for attachments
      const tmpAttachmentsDir = path.join(
        os.tmpdir(),
        `chat-attachments-${claimed.metadata.chatId}`,
      );
      if (!fs.existsSync(tmpAttachmentsDir)) {
        fs.mkdirSync(tmpAttachmentsDir, { recursive: true });
      }

      try {
        const messages = await downloadChat(page, adapter, claimed.metadata, tmpAttachmentsDir);

        const chatExport: ChatExport = {
          metadata: claimed.metadata,
          messages,
        };

        if (isUpdate) {
          // Update existing chat atomically
          maildir.updateExistingChat(chatExport, tmpAttachmentsDir);
          updated++;
          console.log(`  ✓ Updated ${messages.length} messages`);
        } else {
          // New download
          maildir.completeChatDownload(claimed.filename, chatExport, tmpAttachmentsDir);
          newDownloads++;
          console.log(`  ✓ Saved ${messages.length} messages`);
        }

        // Clean up temp attachments directory
        try {
          if (fs.existsSync(tmpAttachmentsDir)) {
            fs.rmSync(tmpAttachmentsDir, { recursive: true, force: true });
          }
        } catch {
          // Ignore cleanup errors
        }
      } catch (error: any) {
        console.error(`  ✗ Failed: ${error}`);
        maildir.failChatDownload(claimed.filename);

        // Clean up temp attachments directory on error
        try {
          if (fs.existsSync(tmpAttachmentsDir)) {
            fs.rmSync(tmpAttachmentsDir, { recursive: true, force: true });
          }
        } catch {
          // Ignore cleanup errors
        }
      }
    }

    const finalStats = maildir.getStats();
    console.log(`\n=== Download Summary ===`);
    console.log(`New downloads: ${newDownloads}`);
    console.log(`Updates: ${updated}`);
    console.log(`Total processed: ${processed}`);
    console.log(`Final stats: new=${finalStats.new} tmp=${finalStats.tmp} cur=${finalStats.cur}`);
  } finally {
    await context.close();
  }
}

/**
 * Download chats - dispatches to parallel or single-threaded implementation
 */
async function downloadChats(service: string, workers: number = 1): Promise<void> {
  if (workers > 1) {
    await downloadChatsParallel(service, workers);
  } else {
    await downloadChatsSingle(service);
  }
}

// =============================================================================
// Other Commands
// =============================================================================

/**
 * Sync chats: Discover + Download in one operation
 *
 * @param service - Service name
 * @param incremental - Enable incremental sync mode
 * @param workers - Number of parallel workers (default: 1)
 */
async function syncChats(
  service: string,
  incremental: boolean = false,
  workers: number = 1,
): Promise<void> {
  console.log('=== Discovery Phase ===');
  await discoverChats(service, incremental);

  console.log('\n=== Download Phase ===');
  await downloadChats(service, workers);
}

function resumeChats(service: string): void {
  const maildir = new ChatMaildir(EXPORTS_BASE, service);
  const moved = maildir.resumeInterrupted();
  console.log(`Resumed ${moved} interrupted downloads`);

  const stats = maildir.getStats();
  console.log(`Maildir stats: new=${stats.new} tmp=${stats.tmp} cur=${stats.cur}`);
}

function showStats(service: string): void {
  const maildir = new ChatMaildir(EXPORTS_BASE, service);
  const stats = maildir.getStats();

  console.log(`\nMaildir statistics for ${service}:`);
  console.log(`  new/: ${stats.new} chats (queued for download)`);
  console.log(`  tmp/: ${stats.tmp} chats (currently downloading)`);
  console.log(`  cur/: ${stats.cur} chats (fully downloaded)`);
  console.log(`  Total discovered: ${stats.new + stats.tmp + stats.cur}`);
}

/**
 * Migrate legacy exports to Maildir format
 *
 * This command converts old-format chat exports (JSON files directly in
 * chat-exports/) to the new Maildir format (chat-exports/{service}/{cur}).
 *
 * Options:
 *   --dry-run: Preview migration without modifying files
 *   --remove-legacy: Remove legacy files after successful migration
 *   --all: Migrate all services
 *
 * @param service - Service name or "--all" for all services
 * @param args - Command line arguments
 */
function migrateExports(service: string | undefined, args: string[]): void {
  const dryRun = args.includes('--dry-run');
  const removeLegacy = args.includes('--remove-legacy');
  const migrateAll = service === '--all' || args.includes('--all');

  // Check if service is provided (or --all flag)
  if (!service && !migrateAll) {
    console.error('Error: Service name required');
    console.log('Usage: chat-sync migrate <service> [options]');
    console.log('       chat-sync migrate --all [options]');
    console.log(`Available services: ${Object.keys(adapters).join(', ')}`);
    process.exit(1);
  }

  // Safety check: prompt user if removing legacy files without dry-run
  if (removeLegacy && !dryRun) {
    console.log('WARNING: --remove-legacy will permanently delete legacy files!');
    console.log('Recommendation: Run with --dry-run first to preview changes.\n');
  }

  // Determine services to migrate
  const servicesToMigrate = migrateAll ? Object.keys(adapters) : [service!];

  // Validate service names
  for (const svc of servicesToMigrate) {
    if (!adapters[svc.toLowerCase()]) {
      console.error(`Unknown service: ${svc}`);
      console.log(`Available: ${Object.keys(adapters).join(', ')}`);
      process.exit(1);
    }
  }

  // Migrate each service
  for (const svc of servicesToMigrate) {
    const options: MigrationOptions = {
      service: svc,
      exportsBase: EXPORTS_BASE,
      dryRun,
      removeLegacy,
      verbose: true, // Always show progress for migrate command
    };

    const stats = migrateLegacyExports(options);
    printMigrationSummary(svc, stats, dryRun);

    // Add spacing between services if migrating multiple
    if (servicesToMigrate.length > 1) {
      console.log('\n' + '='.repeat(50) + '\n');
    }
  }
}

// =============================================================================
// CLI
// =============================================================================

async function main() {
  const args = process.argv.slice(2);

  if (args.length < 1) {
    console.log('Usage:');
    console.log('  chat-sync discover <service> [--profile <name>] [--incremental]');
    console.log('  chat-sync download <service> [--profile <name>] [--workers N]');
    console.log('  chat-sync sync <service> [--profile <name>] [--incremental] [--workers N]');
    console.log('  chat-sync resume <service>');
    console.log('  chat-sync stats <service>');
    console.log('  chat-sync migrate <service> [--dry-run] [--remove-legacy] [--all]');
    console.log('');
    console.log('Options:');
    console.log(
      '  --profile <name>   Use specific browser profile (default: "' + DEFAULT_PROFILE + '")',
    );
    console.log('  --incremental      Only discover new/updated chats');
    console.log('  --workers N        Number of parallel download workers');
    console.log('');
    console.log('Available services: ' + Object.keys(adapters).join(', '));
    console.log('');
    console.log('Profile examples:');
    console.log('  chat-sync discover chatgpt --profile zahary');
    console.log('  chat-sync sync gemini --profile metacraft --workers 2');
    console.log('');
    console.log('Incremental sync examples:');
    console.log('  chat-sync discover chatgpt --incremental       # Detect new/updated chats');
    console.log('  chat-sync sync gemini --incremental            # Full incremental sync');
    console.log('  chat-sync sync claude --incremental --workers 2 # Parallel incremental sync');
    console.log('');
    console.log('Migration examples:');
    console.log('  chat-sync migrate chatgpt --dry-run    # Preview migration');
    console.log('  chat-sync migrate claude                # Migrate (keep legacy files)');
    console.log('  chat-sync migrate grok --remove-legacy  # Migrate and remove legacy');
    console.log('  chat-sync migrate --all                 # Migrate all services');
    process.exit(1);
  }

  const command = args[0];
  const service = args[1];
  const incremental = args.includes('--incremental');

  switch (command) {
    case 'discover':
      await discoverChats(service, incremental);
      break;

    case 'download': {
      const workers = args.includes('--workers')
        ? parseInt(args[args.indexOf('--workers') + 1])
        : 1;
      await downloadChats(service, workers);
      break;
    }

    case 'sync': {
      const workers = args.includes('--workers')
        ? parseInt(args[args.indexOf('--workers') + 1])
        : 1;
      await syncChats(service, incremental, workers);
      break;
    }

    case 'resume':
      resumeChats(service);
      break;

    case 'stats':
      showStats(service);
      break;

    case 'migrate':
      migrateExports(service, args);
      break;

    default:
      console.error(`Unknown command: ${command}`);
      process.exit(1);
  }
}

main().catch(console.error);
