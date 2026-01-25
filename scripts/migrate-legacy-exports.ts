#!/usr/bin/env npx ts-node --esm
/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * Migration tool for converting legacy chat exports to Maildir format
 *
 * This tool migrates chat exports from the old format (JSON files directly in
 * chat-exports/{service}/) to the new Maildir format (chat-exports/{service}/{new,tmp,cur}/).
 *
 * Legacy format:
 *   - Files: chat-exports/{service}_{chatId}_{title}.json
 *   - Structure: { metadata: {...}, messages: [...] }
 *
 * Maildir format:
 *   - Files: chat-exports/{service}/cur/{timestamp}.{chatId}.{service}
 *   - Structure: Same as legacy but in Maildir subdirectory
 *
 * The migration process:
 *   1. Scans for legacy files (not in new/tmp/cur subdirectories)
 *   2. Validates JSON structure
 *   3. Converts to Maildir format in cur/ directory
 *   4. Optionally removes legacy files after successful migration
 *
 * Safety features:
 *   - Non-destructive by default (keeps legacy files)
 *   - Dry-run mode for preview
 *   - Validation before migration
 *   - Skips duplicates (chats already in Maildir)
 */

import * as fs from 'fs';
import * as path from 'path';

// =============================================================================
// Types
// =============================================================================

/**
 * Metadata structure in legacy exports
 * This matches the ChatMetadata interface but includes additional fields
 * that may be present in legacy exports
 */
interface LegacyMetadata {
  chatId: string;
  url: string;
  title: string;
  service: string;
  exportedAt?: string; // ISO timestamp when export completed
  discoveredAt?: string; // ISO timestamp when chat was discovered
  messageCount?: number; // Number of messages (convenience field)
}

/**
 * Message structure in legacy exports
 */
interface LegacyMessage {
  role: 'user' | 'assistant';
  content: string;
  timestamp?: string;
}

/**
 * Complete legacy export structure
 */
interface LegacyExport {
  metadata: LegacyMetadata;
  messages: LegacyMessage[];
}

/**
 * Migration result for a single file
 */
interface MigrationResult {
  success: boolean;
  legacyPath: string;
  maildirPath?: string;
  error?: string;
  chatId?: string;
  title?: string;
}

/**
 * Migration statistics
 */
interface MigrationStats {
  total: number; // Total legacy files found
  migrated: number; // Successfully migrated
  skipped: number; // Skipped (already in Maildir)
  failed: number; // Failed validation/migration
  removed: number; // Legacy files removed (if --remove-legacy)
}

/**
 * Migration options
 */
export interface MigrationOptions {
  service: string; // Service name (chatgpt, claude, etc.)
  exportsBase: string; // Base directory for exports
  dryRun: boolean; // Preview without modifying files
  removeLegacy: boolean; // Remove legacy files after migration
  verbose: boolean; // Show detailed progress
}

// =============================================================================
// Legacy Export Scanner
// =============================================================================

/**
 * Find all legacy export files for a service
 *
 * Legacy files are JSON files directly in chat-exports/ that:
 * - Match the pattern: {service}_{chatId}_{title}.json
 * - Are NOT in Maildir subdirectories (new/, tmp/, cur/)
 *
 * @param exportsBase - Base directory for exports
 * @param service - Service name
 * @returns Array of legacy file paths
 */
function findLegacyExports(exportsBase: string, service: string): string[] {
  const legacyFiles: string[] = [];

  // Check if exports directory exists
  if (!fs.existsSync(exportsBase)) {
    return legacyFiles;
  }

  // List all files in exports directory
  const files = fs.readdirSync(exportsBase);

  // Filter for legacy format files for this service
  // Legacy format: {service}_{chatId}_{title}.json
  const pattern = new RegExp(`^${service}_[^_]+_.+\\.json$`, 'i');

  for (const file of files) {
    const filePath = path.join(exportsBase, file);

    // Skip directories (including Maildir subdirectories)
    const stats = fs.statSync(filePath);
    if (!stats.isFile()) continue;

    // Check if filename matches legacy pattern
    if (pattern.test(file)) {
      legacyFiles.push(filePath);
    }
  }

  return legacyFiles;
}

// =============================================================================
// Legacy Export Validation
// =============================================================================

/**
 * Validate legacy export structure
 *
 * Checks that the JSON file has the expected structure:
 * - Has metadata object with required fields
 * - Has messages array
 * - Messages have valid role and content
 *
 * @param data - Parsed JSON data
 * @returns Error message if invalid, undefined if valid
 */
function validateLegacyExport(data: any): string | undefined {
  // Check root structure
  if (typeof data !== 'object' || data === null) {
    return 'Invalid JSON structure: expected object';
  }

  // Check metadata
  if (!data.metadata || typeof data.metadata !== 'object') {
    return 'Missing or invalid metadata object';
  }

  const meta = data.metadata;

  // Check required metadata fields
  if (!meta.chatId || typeof meta.chatId !== 'string') {
    return 'Missing or invalid metadata.chatId';
  }

  if (!meta.service || typeof meta.service !== 'string') {
    return 'Missing or invalid metadata.service';
  }

  if (!meta.title || typeof meta.title !== 'string') {
    return 'Missing or invalid metadata.title';
  }

  if (!meta.url || typeof meta.url !== 'string') {
    return 'Missing or invalid metadata.url';
  }

  // Check messages
  if (!Array.isArray(data.messages)) {
    return 'Missing or invalid messages array';
  }

  // Validate each message
  for (let i = 0; i < data.messages.length; i++) {
    const msg = data.messages[i];

    if (typeof msg !== 'object' || msg === null) {
      return `Invalid message at index ${i}: expected object`;
    }

    if (msg.role !== 'user' && msg.role !== 'assistant') {
      return `Invalid message role at index ${i}: expected 'user' or 'assistant'`;
    }

    if (typeof msg.content !== 'string') {
      return `Invalid message content at index ${i}: expected string`;
    }
  }

  return undefined; // Valid
}

/**
 * Parse and validate a legacy export file
 *
 * @param filePath - Path to legacy JSON file
 * @returns Parsed export or error message
 */
function parseLegacyExport(
  filePath: string,
): { success: true; export: LegacyExport } | { success: false; error: string } {
  try {
    // Read file
    const content = fs.readFileSync(filePath, 'utf-8');

    // Parse JSON
    let data: any;
    try {
      data = JSON.parse(content);
    } catch (parseError: any) {
      return {
        success: false,
        error: `JSON parse error: ${parseError.message}`,
      };
    }

    // Validate structure
    const validationError = validateLegacyExport(data);
    if (validationError) {
      return {
        success: false,
        error: validationError,
      };
    }

    return {
      success: true,
      export: data as LegacyExport,
    };
  } catch (error: any) {
    return {
      success: false,
      error: `Failed to read file: ${error.message}`,
    };
  }
}

// =============================================================================
// Maildir Conversion
// =============================================================================

/**
 * Generate Maildir filename from legacy export
 *
 * Maildir format: {timestamp}.{chatId}.{service}
 * Where timestamp is Unix epoch milliseconds
 *
 * Priority for timestamp:
 * 1. discoveredAt (if present)
 * 2. exportedAt (if present)
 * 3. Current time (fallback)
 *
 * The chatId is sanitized to replace any problematic characters
 *
 * @param legacyExport - Parsed legacy export
 * @returns Maildir filename
 */
function generateMaildirFilename(legacyExport: LegacyExport): string {
  const { metadata } = legacyExport;

  // Determine timestamp
  let timestamp: number;
  if (metadata.discoveredAt) {
    timestamp = new Date(metadata.discoveredAt).getTime();
  } else if (metadata.exportedAt) {
    timestamp = new Date(metadata.exportedAt).getTime();
  } else {
    timestamp = Date.now();
  }

  // Sanitize chatId (replace problematic characters with underscores)
  const sanitizedId = metadata.chatId.replace(/[/:]/g, '_');

  return `${timestamp}.${sanitizedId}.${metadata.service}`;
}

/**
 * Check if chat is already in Maildir (cur/ directory)
 *
 * @param exportsBase - Base directory for exports
 * @param service - Service name
 * @param chatId - Chat ID to check
 * @returns true if chat exists in cur/, false otherwise
 */
function isChatInMaildir(exportsBase: string, service: string, chatId: string): boolean {
  const curDir = path.join(exportsBase, service, 'cur');

  if (!fs.existsSync(curDir)) {
    return false;
  }

  // Sanitize chatId for comparison (same as generateMaildirFilename)
  const sanitizedId = chatId.replace(/[/:]/g, '_');

  // List files in cur/ and check for matching chatId
  const files = fs.readdirSync(curDir);
  return files.some(file => {
    // Maildir filename format: {timestamp}.{chatId}.{service}
    const parts = file.split('.');
    if (parts.length < 3) return false;

    // Extract chatId (middle part)
    const fileId = parts[1];
    return fileId === sanitizedId;
  });
}

/**
 * Convert legacy export to Maildir format
 *
 * The legacy export already has the correct structure (metadata + messages),
 * but we add discoveredAt if missing (for consistency with new exports)
 *
 * @param legacyExport - Parsed legacy export
 * @returns Maildir export (ready to write to cur/)
 */
function convertToMaildirFormat(legacyExport: LegacyExport): LegacyExport {
  // Add discoveredAt if missing (use exportedAt or current time)
  if (!legacyExport.metadata.discoveredAt) {
    if (legacyExport.metadata.exportedAt) {
      legacyExport.metadata.discoveredAt = legacyExport.metadata.exportedAt;
    } else {
      legacyExport.metadata.discoveredAt = new Date().toISOString();
    }
  }

  return legacyExport;
}

/**
 * Ensure Maildir directory structure exists
 *
 * Creates service/new, service/tmp, service/cur if missing
 *
 * @param exportsBase - Base directory for exports
 * @param service - Service name
 */
function ensureMaildirStructure(exportsBase: string, service: string): void {
  const servicePath = path.join(exportsBase, service);

  for (const dir of ['new', 'tmp', 'cur']) {
    const dirPath = path.join(servicePath, dir);
    if (!fs.existsSync(dirPath)) {
      fs.mkdirSync(dirPath, { recursive: true });
    }
  }
}

/**
 * Migrate a single legacy export to Maildir format
 *
 * Steps:
 * 1. Parse and validate legacy export
 * 2. Check if already in Maildir (skip if yes)
 * 3. Convert to Maildir format
 * 4. Write to cur/ directory
 * 5. Optionally remove legacy file
 *
 * @param legacyPath - Path to legacy JSON file
 * @param options - Migration options
 * @returns Migration result
 */
function migrateSingleExport(legacyPath: string, options: MigrationOptions): MigrationResult {
  const { service, exportsBase, dryRun, removeLegacy } = options;

  // Parse legacy export
  const parseResult = parseLegacyExport(legacyPath);
  if (!parseResult.success) {
    return {
      success: false,
      legacyPath,
      error: (parseResult as { success: false; error: string }).error,
    };
  }

  const legacyExport = parseResult.export;
  const { chatId, title } = legacyExport.metadata;

  // Check if already in Maildir
  if (isChatInMaildir(exportsBase, service, chatId)) {
    return {
      success: true,
      legacyPath,
      chatId,
      title,
      error: 'Already in Maildir (skipped)',
    };
  }

  // Generate Maildir filename
  const filename = generateMaildirFilename(legacyExport);
  const maildirPath = path.join(exportsBase, service, 'cur', filename);

  // Dry run - don't modify files
  if (dryRun) {
    return {
      success: true,
      legacyPath,
      maildirPath,
      chatId,
      title,
    };
  }

  try {
    // Ensure Maildir structure exists
    ensureMaildirStructure(exportsBase, service);

    // Convert to Maildir format
    const maildirExport = convertToMaildirFormat(legacyExport);

    // Write to cur/
    fs.writeFileSync(maildirPath, JSON.stringify(maildirExport, null, 2));

    // Remove legacy file if requested
    if (removeLegacy) {
      fs.unlinkSync(legacyPath);
    }

    return {
      success: true,
      legacyPath,
      maildirPath,
      chatId,
      title,
    };
  } catch (error: any) {
    return {
      success: false,
      legacyPath,
      chatId,
      title,
      error: `Migration failed: ${error.message}`,
    };
  }
}

// =============================================================================
// Migration Orchestration
// =============================================================================

/**
 * Migrate all legacy exports for a service
 *
 * @param options - Migration options
 * @returns Migration statistics
 */
export function migrateLegacyExports(options: MigrationOptions): MigrationStats {
  const { service, exportsBase, verbose, dryRun } = options;

  // Initialize stats
  const stats: MigrationStats = {
    total: 0,
    migrated: 0,
    skipped: 0,
    failed: 0,
    removed: 0,
  };

  // Find legacy exports
  const legacyFiles = findLegacyExports(exportsBase, service);
  stats.total = legacyFiles.length;

  if (stats.total === 0) {
    if (verbose) {
      console.log(`No legacy exports found for ${service}`);
    }
    return stats;
  }

  if (verbose) {
    console.log(`Found ${stats.total} legacy export(s) for ${service}`);
    if (dryRun) {
      console.log('DRY RUN: No files will be modified\n');
    }
  }

  // Migrate each file
  for (let i = 0; i < legacyFiles.length; i++) {
    const legacyPath = legacyFiles[i];
    const filename = path.basename(legacyPath);

    if (verbose) {
      console.log(`[${i + 1}/${stats.total}] ${filename}`);
    }

    const result = migrateSingleExport(legacyPath, options);

    if (!result.success) {
      stats.failed++;
      if (verbose) {
        console.log(`  ✗ Failed: ${result.error}`);
      }
    } else if (result.error?.includes('Already in Maildir')) {
      stats.skipped++;
      if (verbose) {
        console.log(`  ⊘ Skipped: ${result.title} (${result.chatId})`);
      }
    } else {
      stats.migrated++;
      if (verbose) {
        console.log(`  ✓ Migrated: ${result.title} (${result.chatId})`);
        if (result.maildirPath) {
          console.log(`    → ${path.basename(result.maildirPath)}`);
        }
      }

      // Track removals
      if (options.removeLegacy && !dryRun) {
        stats.removed++;
      }
    }
  }

  return stats;
}

/**
 * Print migration summary
 *
 * @param service - Service name
 * @param stats - Migration statistics
 * @param dryRun - Whether this was a dry run
 */
export function printMigrationSummary(
  service: string,
  stats: MigrationStats,
  dryRun: boolean,
): void {
  console.log('\n=== Migration Summary ===');
  console.log(`Service: ${service}`);
  console.log(`Total legacy exports: ${stats.total}`);
  console.log(`Successfully migrated: ${stats.migrated}`);
  console.log(`Skipped (already in Maildir): ${stats.skipped}`);
  console.log(`Failed: ${stats.failed}`);

  if (stats.removed > 0) {
    console.log(`Legacy files removed: ${stats.removed}`);
  }

  if (dryRun) {
    console.log('\nDRY RUN: No files were modified');
  }

  // Show recommendations
  if (stats.failed > 0) {
    console.log('\nRecommendation: Fix validation errors before retrying migration');
  } else if (stats.migrated > 0 && !dryRun) {
    console.log('\nMigration completed successfully!');
    if (stats.removed === 0) {
      console.log('Legacy files have been preserved.');
      console.log('To remove them, run with --remove-legacy flag.');
    }
  }
}

// =============================================================================
// CLI Entry Point
// =============================================================================

/**
 * Main entry point for CLI usage
 */
export async function main() {
  const args = process.argv.slice(2);

  // Parse command line arguments
  if (args.length < 1) {
    console.log('Usage: migrate-legacy-exports <service> [options]');
    console.log('');
    console.log('Options:');
    console.log('  --dry-run         Preview migration without modifying files');
    console.log('  --remove-legacy   Remove legacy files after successful migration');
    console.log('  --verbose         Show detailed progress');
    console.log('  --exports-base    Custom exports directory (default: ./chat-exports)');
    console.log('');
    console.log('Examples:');
    console.log('  npx ts-node scripts/migrate-legacy-exports.ts chatgpt --dry-run');
    console.log('  npx ts-node scripts/migrate-legacy-exports.ts claude --remove-legacy');
    process.exit(1);
  }

  const service = args[0];
  const dryRun = args.includes('--dry-run');
  const removeLegacy = args.includes('--remove-legacy');
  const verbose = args.includes('--verbose') || dryRun; // Verbose in dry-run

  const exportsBaseIndex = args.indexOf('--exports-base');
  const exportsBase =
    exportsBaseIndex !== -1 && args[exportsBaseIndex + 1]
      ? args[exportsBaseIndex + 1]
      : './chat-exports';

  const options: MigrationOptions = {
    service,
    exportsBase,
    dryRun,
    removeLegacy,
    verbose,
  };

  // Run migration
  const stats = migrateLegacyExports(options);

  // Print summary
  printMigrationSummary(service, stats, dryRun);
}

// Run CLI if executed directly
if (import.meta.url === `file://${process.argv[1]}`) {
  main().catch(console.error);
}
