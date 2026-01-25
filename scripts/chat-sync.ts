#!/usr/bin/env npx ts-node --esm
/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * Chat Sync - Maildir-based chat export and synchronization
 *
 * Commands:
 *   discover <service>           List all chats and add to new/
 *   download <service> [--workers N]  Download chats from new/ to cur/
 *   sync <service>              Discover + download in one go
 *   resume <service>            Move interrupted downloads (tmp/) back to new/
 *   stats <service>             Show Maildir statistics
 *
 * Examples:
 *   npx ts-node scripts/chat-sync.ts discover chatgpt
 *   npx ts-node scripts/chat-sync.ts download chatgpt --workers 3
 *   npx ts-node scripts/chat-sync.ts sync gemini
 *   npx ts-node scripts/chat-sync.ts resume grok
 *   npx ts-node scripts/chat-sync.ts stats claude
 */

import { chromium, type BrowserContext, type Page } from 'playwright';
import * as fs from 'fs';
import * as path from 'path';
import * as os from 'os';
import { execSync } from 'child_process';

// Import interfaces and adapters
import type { IChatServiceAdapter } from './chat-export-interfaces.js';
import { ChatGPTAdapter } from './extractors/chatgpt-adapter.js';
import { ClaudeAdapter } from './extractors/claude-adapter.js';
import { GeminiAdapter } from './extractors/gemini-adapter.js';
import { GrokAdapter } from './extractors/grok-adapter.js';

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

  completeChatDownload(filename: string, chatExport: ChatExport): void {
    const tmpPath = path.join(this.baseDir, this.service, 'tmp', filename);
    const curPath = path.join(this.baseDir, this.service, 'cur', filename);

    fs.writeFileSync(tmpPath, JSON.stringify(chatExport, null, 2));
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
}

// =============================================================================
// Configuration
// =============================================================================

const PROFILES_BASE = path.join(os.homedir(), '.local/share/agent-browser-profiles');
const DEFAULT_PROFILE = 'default';
const EXPORTS_BASE = './chat-exports';

// Adapter registry - maps service names to their adapters
const adapters: Record<string, IChatServiceAdapter> = {
  chatgpt: new ChatGPTAdapter(),
  claude: new ClaudeAdapter(),
  gemini: new GeminiAdapter(),
  grok: new GrokAdapter(),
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

  const profilePath = path.join(PROFILES_BASE, DEFAULT_PROFILE, 'browsers/chromium');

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

async function discoverChats(service: string): Promise<void> {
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

    let added = 0;
    for (const chat of chats) {
      maildir.addDiscoveredChat(chat);
      added++;
    }

    const stats = maildir.getStats();
    console.log(`\nAdded ${added} new chats`);
    console.log(`Maildir stats: new=${stats.new} tmp=${stats.tmp} cur=${stats.cur}`);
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
): Promise<ChatMessage[]> {
  console.log(`  Downloading messages for ${metadata.chatId}...`);

  // Navigate to chat - use domcontentloaded for Gemini, networkidle for others
  const waitUntil = adapter.config.name === 'Gemini' ? 'domcontentloaded' : 'networkidle';
  await page.goto(metadata.url, { waitUntil, timeout: 60000 });

  // Use adapter to load and extract all messages with scrolling support
  // This ensures all messages are loaded before extraction (handles lazy loading)
  return await adapter.loadAndExtractMessages(page, metadata);
}

async function downloadChats(service: string, _workers: number = 1): Promise<void> {
  const adapter = adapters[service.toLowerCase()];
  if (!adapter) {
    console.error(`Unknown service: ${service}`);
    console.log(`Available: ${Object.keys(adapters).join(', ')}`);
    process.exit(1);
  }

  const maildir = new ChatMaildir(EXPORTS_BASE, service);
  const stats = maildir.getStats();

  console.log(`Starting download for ${service}`);
  console.log(`Maildir stats: new=${stats.new} tmp=${stats.tmp} cur=${stats.cur}`);

  if (stats.new === 0) {
    console.log('No chats to download. Run "discover" first.');
    return;
  }

  // For now, single-threaded download
  // TODO: Implement parallel workers (_workers parameter reserved for future use)
  const context = await launchBrowser(service);
  const page = await context.newPage();

  let processed = 0;

  try {
    while (true) {
      const claimed = maildir.claimChatForDownload();
      if (!claimed) break;

      processed++;
      console.log(`[${processed}/${stats.new}] ${claimed.metadata.title}`);

      try {
        const messages = await downloadChat(page, adapter, claimed.metadata);

        const chatExport: ChatExport = {
          metadata: claimed.metadata,
          messages,
        };

        maildir.completeChatDownload(claimed.filename, chatExport);
        console.log(`  ✓ Saved ${messages.length} messages`);
      } catch (error) {
        console.error(`  ✗ Failed: ${error}`);
        maildir.failChatDownload(claimed.filename);
      }
    }

    const finalStats = maildir.getStats();
    console.log(`\nDownload complete!`);
    console.log(`Final stats: new=${finalStats.new} tmp=${finalStats.tmp} cur=${finalStats.cur}`);
  } finally {
    await context.close();
  }
}

// =============================================================================
// Other Commands
// =============================================================================

async function syncChats(service: string): Promise<void> {
  console.log('=== Discovery Phase ===');
  await discoverChats(service);

  console.log('\n=== Download Phase ===');
  await downloadChats(service, 1);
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

// =============================================================================
// CLI
// =============================================================================

async function main() {
  const args = process.argv.slice(2);

  if (args.length < 1) {
    console.log('Usage:');
    console.log('  chat-sync discover <service>');
    console.log('  chat-sync download <service> [--workers N]');
    console.log('  chat-sync sync <service>');
    console.log('  chat-sync resume <service>');
    console.log('  chat-sync stats <service>');
    console.log('');
    console.log('Available services: ' + Object.keys(adapters).join(', '));
    process.exit(1);
  }

  const command = args[0];
  const service = args[1];

  switch (command) {
    case 'discover':
      await discoverChats(service);
      break;

    case 'download': {
      const workers = args.includes('--workers')
        ? parseInt(args[args.indexOf('--workers') + 1])
        : 1;
      await downloadChats(service, workers);
      break;
    }

    case 'sync':
      await syncChats(service);
      break;

    case 'resume':
      resumeChats(service);
      break;

    case 'stats':
      showStats(service);
      break;

    default:
      console.error(`Unknown command: ${command}`);
      process.exit(1);
  }
}

main().catch(console.error);
