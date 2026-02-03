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

import type { BrowserContext, Page } from 'playwright';
import * as fs from 'fs';
import * as path from 'path';
import * as os from 'os';
import { Worker } from 'node:worker_threads';
import { fileURLToPath } from 'node:url';

// Import interfaces and adapters
import type { IChatServiceAdapter } from './chat-export-interfaces.js';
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
import { getProfilesBaseDir, parseProfileFromArgs } from './agent-browser-profiles.js';
import { ChatMaildir } from './chat-maildir.js';
import { extractThread } from './thread-extractor.js';
import { BrowserLauncher } from './browser-launcher.js';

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

/**
 * Launch browser using the centralized BrowserLauncher
 * This replaces the old launchBrowser and configurePersistentCompositor functions
 */
async function launchBrowser(service: string): Promise<BrowserContext> {
  console.log(`Launching browser for ${service}...`);
  return BrowserLauncher.launch({
    profileName: DEFAULT_PROFILE,
    headless: true,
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

/**
 * Download a single chat using the unified thread extractor
 *
 * This function now uses the thread-extractor module which handles:
 * - Message extraction
 * - Canvas document extraction (NEWLY INTEGRATED!)
 * - Research document extraction
 * - Attachment extraction
 *
 * @param page - Playwright page (reused for efficiency)
 * @param adapter - Service adapter (used to determine service name)
 * @param metadata - Chat metadata
 * @param attachmentsDir - Directory for attachments (currently unused, kept for compatibility)
 * @returns Array of chat messages with all content embedded
 */
async function downloadChat(
  page: Page,
  adapter: IChatServiceAdapter,
  metadata: ChatMetadata,
  _attachmentsDir?: string,
): Promise<ChatMessage[]> {
  console.log(`  Downloading messages for ${metadata.chatId}...`);

  // Get the browser context from the page
  const context = page.context();

  // Use extractThread() with the existing page and context
  // This ensures all content types are extracted: messages, canvas, research, attachments
  const result = await extractThread(adapter.config.name.toLowerCase(), metadata.url, {
    page, // Reuse existing page
    browserContext: context, // Reuse existing context
    outputDir: EXPORTS_BASE, // Save to maildir base
    extractCanvas: true, // CRITICAL: Canvas extraction now enabled!
    extractResearch: true,
    extractAttachments: true,
  });

  // Log extracted content summary
  if (result.canvasDocuments.length > 0) {
    console.log(`    Found ${result.canvasDocuments.length} canvas document(s)`);
  }
  if (result.researchDocuments.length > 0) {
    console.log(`    Found ${result.researchDocuments.length} research document(s)`);
  }
  if (result.attachments.length > 0) {
    console.log(`    Found ${result.attachments.length} attachment(s)`);
  }

  // Return messages (with canvas, research, and attachments embedded)
  return result.messages;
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
