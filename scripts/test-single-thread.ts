#!/usr/bin/env npx tsx
/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * Test Single Thread - Simple CLI for Thread Extraction
 *
 * Command-line tool for testing thread extraction from a single chat.
 * Useful for:
 * - Testing extraction with different services
 * - Debugging canvas/research extraction
 * - Verifying profile-based authentication
 * - Manual extraction of individual threads
 *
 * Replaces test-deep-research.ts with broader functionality.
 *
 * Usage:
 *   # Basic extraction
 *   npx tsx scripts/test-single-thread.ts chatgpt <chat-url>
 *
 *   # With specific profile
 *   npx tsx scripts/test-single-thread.ts chatgpt <chat-url> --profile zahary
 *
 *   # Visible browser for debugging
 *   npx tsx scripts/test-single-thread.ts claude <chat-url> --visible
 *
 *   # Disable specific content types
 *   npx tsx scripts/test-single-thread.ts gemini <chat-url> --no-canvas --no-attachments
 *
 *   # Save to maildir structure
 *   npx tsx scripts/test-single-thread.ts chatgpt <chat-url> --save-maildir
 *
 *   # Specify output directory
 *   npx tsx scripts/test-single-thread.ts grok <chat-url> --output ./my-exports
 *
 * Examples:
 *   npx tsx scripts/test-single-thread.ts chatgpt https://chatgpt.com/c/abc123 --profile zahary
 *   npx tsx scripts/test-single-thread.ts claude https://claude.ai/chat/xyz789 --visible
 *   npx tsx scripts/test-single-thread.ts gemini https://gemini.google.com/app/def456 --save-maildir
 */

import { extractThread } from './thread-extractor.js';
import { CliUtils } from './cli-utils.js';
import { ChatMaildir } from './chat-maildir.js';
import * as path from 'path';

async function main() {
  console.log('='.repeat(80));
  console.log('Test Single Thread Extraction');
  console.log('='.repeat(80));
  console.log();

  // Parse arguments
  const service = CliUtils.getService();
  const chatUrl = CliUtils.getChatUrl();
  const profileName = CliUtils.getProfile();
  const visible = CliUtils.hasArg('--visible');
  const saveMaildir = CliUtils.hasArg('--save-maildir');
  const outputDir = CliUtils.getArg('--output') || './test-exports';

  // Content type flags (default: true unless --no-* is specified)
  const extractCanvas = !CliUtils.hasArg('--no-canvas');
  const extractResearch = !CliUtils.hasArg('--no-research');
  const extractAttachments = !CliUtils.hasArg('--no-attachments');

  // Validate required arguments
  if (!service) {
    console.error('ERROR: Service name is required');
    console.error('Usage: npx tsx scripts/test-single-thread.ts <service> <chat-url> [options]');
    console.error('');
    console.error('Services: chatgpt, claude, gemini, grok, deepseek');
    console.error('');
    console.error('Options:');
    console.error('  --profile <name>        Profile to use (default: from AGENT_BROWSER_PROFILE)');
    console.error('  --visible               Run in visible mode (default: headless)');
    console.error('  --save-maildir          Save to maildir structure (default: simple export)');
    console.error('  --output <dir>          Output directory (default: ./test-exports)');
    console.error('  --no-canvas             Skip canvas extraction');
    console.error('  --no-research           Skip research extraction');
    console.error('  --no-attachments        Skip attachment extraction');
    process.exit(1);
  }

  if (!chatUrl) {
    console.error('ERROR: Chat URL is required');
    console.error('Usage: npx tsx scripts/test-single-thread.ts <service> <chat-url> [options]');
    process.exit(1);
  }

  // Display configuration
  console.log('Configuration:');
  console.log(`  Service: ${service}`);
  console.log(`  Chat URL: ${chatUrl}`);
  console.log(`  Profile: ${profileName}`);
  console.log(`  Mode: ${visible ? 'visible' : 'headless'}`);
  console.log(`  Output: ${outputDir}`);
  console.log(`  Save as Maildir: ${saveMaildir ? 'yes' : 'no'}`);
  console.log(`  Extract Canvas: ${extractCanvas ? 'yes' : 'no'}`);
  console.log(`  Extract Research: ${extractResearch ? 'yes' : 'no'}`);
  console.log(`  Extract Attachments: ${extractAttachments ? 'yes' : 'no'}`);
  console.log();

  try {
    // Extract thread
    console.log('Starting extraction...');
    console.log();

    const result = await extractThread(service, chatUrl, {
      profileName,
      headless: !visible,
      outputDir,
      extractCanvas,
      extractResearch,
      extractAttachments,
    });

    // Display results
    console.log();
    console.log('='.repeat(80));
    console.log('Extraction Results');
    console.log('='.repeat(80));
    console.log();
    console.log('Chat Metadata:');
    console.log(`  ID: ${result.metadata.chatId}`);
    console.log(`  Title: ${result.metadata.title}`);
    console.log(`  Service: ${result.metadata.service}`);
    console.log(`  URL: ${result.metadata.url}`);
    console.log();
    console.log('Content:');
    console.log(`  Messages: ${result.messages.length}`);
    console.log(`  Canvas documents: ${result.canvasDocuments.length}`);
    console.log(`  Research documents: ${result.researchDocuments.length}`);
    console.log(`  Attachments: ${result.attachments.length}`);
    console.log();

    // List canvas documents
    if (result.canvasDocuments.length > 0) {
      console.log('Canvas Documents:');
      for (const canvas of result.canvasDocuments) {
        console.log(`  - ${canvas.title || canvas.id} (${canvas.type})`);
        console.log(`    Length: ${canvas.content.length} characters`);
      }
      console.log();
    }

    // List research documents
    if (result.researchDocuments.length > 0) {
      console.log('Research Documents:');
      for (const research of result.researchDocuments) {
        console.log(`  - ${research.title}`);
        console.log(`    Length: ${research.content.length} characters`);
        if (research.wordCount) {
          console.log(`    Word count: ${research.wordCount}`);
        }
        if (research.plan) {
          const planPreview = research.plan.substring(0, 100).replace(/\n/g, ' ');
          console.log(
            `    Research plan: ${planPreview}${research.plan.length > 100 ? '...' : ''}`,
          );
        }
        if (research.queries && research.queries.length > 0) {
          console.log(`    Search queries (${research.queries.length}):`);
          for (const query of research.queries.slice(0, 3)) {
            console.log(`      - ${query}`);
          }
          if (research.queries.length > 3) {
            console.log(`      ... and ${research.queries.length - 3} more`);
          }
        }
      }
      console.log();
    }

    // Save to maildir if requested
    if (saveMaildir) {
      console.log('Saving to maildir structure...');
      const maildir = new ChatMaildir(service.toLowerCase(), outputDir);

      // Create chat export in the format expected by ChatMaildir
      const chatExport = {
        metadata: result.metadata,
        messages: result.messages,
      };

      // Generate filename (same format as ChatMaildir uses)
      const timestamp = Date.now();
      const sanitizedId = result.metadata.chatId.replace(/[:]/g, '_');
      const filename = `${timestamp}.${sanitizedId}.${service.toLowerCase()}`;

      // Complete chat download (this saves to cur/)
      // Note: We don't have an attachments source dir, so pass empty string
      maildir.completeChatDownload(filename, chatExport, '');

      console.log(`  Saved to: ${path.join(outputDir, service.toLowerCase(), 'cur', filename)}`);
      console.log();
    }

    console.log('='.repeat(80));
    console.log('Extraction completed successfully!');
    console.log('='.repeat(80));
  } catch (error) {
    console.error();
    console.error('='.repeat(80));
    console.error('ERROR: Extraction failed');
    console.error('='.repeat(80));
    console.error();
    console.error(error);
    process.exit(1);
  }
}

main().catch(error => {
  console.error('Fatal error:', error);
  process.exit(1);
});
