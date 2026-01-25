#!/usr/bin/env npx ts-node
/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * File Downloader Utility
 *
 * Provides utilities for downloading file attachments from chat services.
 * Features:
 * - Download files via authenticated browser context
 * - Extract MIME types from responses
 * - Compute SHA256 hashes for verification
 * - Handle duplicate filenames
 * - Atomic file writes
 *
 * References:
 * - Playwright download API: https://playwright.dev/docs/downloads
 * - Node.js crypto: https://nodejs.org/api/crypto.html
 */

import * as fs from 'fs';
import * as path from 'path';
import * as crypto from 'crypto';
import type { Page } from 'playwright';
import type { AttachmentMetadata } from './chat-export-interfaces.js';

// =============================================================================
// MIME Type Utilities
// =============================================================================

/**
 * Map of common file extensions to MIME types
 * Used as fallback when Content-Type header is not available
 */
const EXTENSION_TO_MIME: Record<string, string> = {
  // Images
  png: 'image/png',
  jpg: 'image/jpeg',
  jpeg: 'image/jpeg',
  gif: 'image/gif',
  webp: 'image/webp',
  svg: 'image/svg+xml',
  bmp: 'image/bmp',
  ico: 'image/x-icon',

  // Documents
  pdf: 'application/pdf',
  doc: 'application/msword',
  docx: 'application/vnd.openxmlformats-officedocument.wordprocessingml.document',
  xls: 'application/vnd.ms-excel',
  xlsx: 'application/vnd.openxmlformats-officedocument.spreadsheetml.sheet',
  ppt: 'application/vnd.ms-powerpoint',
  pptx: 'application/vnd.openxmlformats-officedocument.presentationml.presentation',
  txt: 'text/plain',
  md: 'text/markdown',
  rtf: 'application/rtf',

  // Code files
  js: 'text/javascript',
  ts: 'text/typescript',
  jsx: 'text/jsx',
  tsx: 'text/tsx',
  py: 'text/x-python',
  rs: 'text/x-rust',
  go: 'text/x-go',
  java: 'text/x-java',
  c: 'text/x-c',
  cpp: 'text/x-c++',
  h: 'text/x-c',
  hpp: 'text/x-c++',
  cs: 'text/x-csharp',
  php: 'text/x-php',
  rb: 'text/x-ruby',
  swift: 'text/x-swift',
  kt: 'text/x-kotlin',
  sh: 'text/x-shellscript',
  bash: 'text/x-shellscript',
  zsh: 'text/x-shellscript',
  fish: 'text/x-shellscript',

  // Data formats
  json: 'application/json',
  xml: 'application/xml',
  csv: 'text/csv',
  yaml: 'text/yaml',
  yml: 'text/yaml',
  toml: 'application/toml',

  // Archives
  zip: 'application/zip',
  tar: 'application/x-tar',
  gz: 'application/gzip',
  bz2: 'application/x-bzip2',
  '7z': 'application/x-7z-compressed',
  rar: 'application/x-rar-compressed',

  // Other
  html: 'text/html',
  css: 'text/css',
  scss: 'text/x-scss',
  sass: 'text/x-sass',
  less: 'text/x-less',
};

/**
 * Get MIME type from filename extension
 * Returns 'application/octet-stream' if extension is unknown
 *
 * @param filename - Filename with extension
 * @returns MIME type
 */
function getMimeTypeFromExtension(filename: string): string {
  const ext = path.extname(filename).toLowerCase().slice(1); // Remove leading dot
  return EXTENSION_TO_MIME[ext] || 'application/octet-stream';
}

/**
 * Extract filename from URL
 * Handles URL-encoded filenames and query parameters
 *
 * @param url - File URL
 * @returns Extracted filename or 'download' if cannot determine
 */
function extractFilenameFromUrl(url: string): string {
  try {
    const urlObj = new URL(url);
    const pathname = urlObj.pathname;
    const filename = path.basename(pathname);

    // Decode URL encoding
    const decoded = decodeURIComponent(filename);

    // If filename is empty or invalid, use 'download'
    if (!decoded || decoded === '/' || decoded === '.') {
      return 'download';
    }

    return decoded;
  } catch {
    return 'download';
  }
}

// =============================================================================
// Hash Utilities
// =============================================================================

/**
 * Compute SHA256 hash of a file
 *
 * @param filepath - Path to file
 * @returns SHA256 hash as hex string
 */
function computeSha256(filepath: string): string {
  const fileBuffer = fs.readFileSync(filepath);
  const hash = crypto.createHash('sha256');
  hash.update(fileBuffer);
  return hash.digest('hex');
}

// =============================================================================
// Filename Utilities
// =============================================================================

/**
 * Generate unique filename by adding numeric suffix if file exists
 * Example: image.png -> image_1.png -> image_2.png
 *
 * @param directory - Directory where file will be stored
 * @param filename - Desired filename
 * @returns Unique filename that doesn't exist in directory
 */
function generateUniqueFilename(directory: string, filename: string): string {
  const ext = path.extname(filename);
  const base = path.basename(filename, ext);

  let uniqueFilename = filename;
  let counter = 1;

  while (fs.existsSync(path.join(directory, uniqueFilename))) {
    uniqueFilename = `${base}_${counter}${ext}`;
    counter++;
  }

  return uniqueFilename;
}

// =============================================================================
// FileDownloader Class
// =============================================================================

/**
 * Options for downloading files
 */
export interface DownloadFileOptions {
  /** Maximum file size in bytes (default: 100MB) */
  maxSize?: number;
  /** Compute SHA256 hash for verification (default: true) */
  computeHash?: boolean;
  /** Timeout in milliseconds (default: 60000) */
  timeout?: number;
}

/**
 * FileDownloader - Handles downloading and storing file attachments
 *
 * Usage:
 *   const downloader = new FileDownloader(page);
 *   const metadata = await downloader.downloadAttachment(url, destPath, filename);
 */
export class FileDownloader {
  private page: Page;
  private defaultMaxSize: number = 100 * 1024 * 1024; // 100MB

  constructor(page: Page) {
    this.page = page;
  }

  /**
   * Download a file attachment using Playwright
   *
   * This method uses Playwright's download API to handle authenticated downloads.
   * The download is triggered by clicking a link or button, and Playwright
   * manages the file transfer.
   *
   * @param url - URL to download from
   * @param destDirectory - Destination directory
   * @param suggestedFilename - Suggested filename (will be made unique if needed)
   * @param options - Download options
   * @returns Attachment metadata
   */
  async downloadAttachment(
    url: string,
    destDirectory: string,
    suggestedFilename?: string,
    options: DownloadFileOptions = {},
  ): Promise<AttachmentMetadata> {
    const { maxSize = this.defaultMaxSize, computeHash = true, timeout = 60000 } = options;

    // Ensure destination directory exists
    if (!fs.existsSync(destDirectory)) {
      fs.mkdirSync(destDirectory, { recursive: true });
    }

    // Determine filename
    let filename = suggestedFilename || extractFilenameFromUrl(url);

    // Make filename unique if it already exists
    filename = generateUniqueFilename(destDirectory, filename);
    const destPath = path.join(destDirectory, filename);

    try {
      // Navigate to URL and trigger download
      // For direct file URLs, we can use fetch with page context cookies
      // Use page.evaluate to download via fetch to maintain authentication
      const downloadResult = await this.page.evaluate(
        async ({ url, timeout }: { url: string; timeout: number }) => {
          const controller = new AbortController();
          const timeoutId = setTimeout(() => controller.abort(), timeout);

          try {
            const response = await fetch(url, {
              signal: controller.signal,
            });

            if (!response.ok) {
              throw new Error(`HTTP ${response.status}: ${response.statusText}`);
            }

            const contentType = response.headers.get('content-type') || '';
            const contentLength = response.headers.get('content-length');
            const arrayBuffer = await response.arrayBuffer();

            return {
              success: true,
              data: Array.from(new Uint8Array(arrayBuffer)),
              contentType,
              size: contentLength ? parseInt(contentLength) : arrayBuffer.byteLength,
            };
          } catch (error: any) {
            return {
              success: false,
              error: error.message || 'Download failed',
            };
          } finally {
            clearTimeout(timeoutId);
          }
        },
        { url, timeout },
      );

      if (!downloadResult.success) {
        throw new Error(downloadResult.error || 'Download failed');
      }

      // Check file size limit
      if (downloadResult.size > maxSize) {
        throw new Error(`File size ${downloadResult.size} exceeds maximum ${maxSize} bytes`);
      }

      // Write file atomically (write to temp file, then rename)
      const tempPath = `${destPath}.tmp`;
      const buffer = Buffer.from(downloadResult.data);
      fs.writeFileSync(tempPath, buffer);
      fs.renameSync(tempPath, destPath);

      // Determine MIME type
      let mimeType = downloadResult.contentType || getMimeTypeFromExtension(filename);
      // Clean up MIME type (remove charset, etc.)
      mimeType = mimeType.split(';')[0].trim();

      // Compute SHA256 hash if requested
      let sha256: string | undefined;
      if (computeHash) {
        sha256 = computeSha256(destPath);
      }

      // Get actual file size
      const stats = fs.statSync(destPath);
      const size = stats.size;

      // Build relative path for metadata
      const relativePath = path.relative(path.dirname(path.dirname(destDirectory)), destPath);

      return {
        filename,
        path: relativePath.replace(/\\/g, '/'), // Normalize to forward slashes
        type: mimeType,
        size,
        url,
        downloadedAt: new Date().toISOString(),
        sha256,
      };
    } catch (error: any) {
      // Clean up temp file if it exists
      const tempPath = `${destPath}.tmp`;
      if (fs.existsSync(tempPath)) {
        fs.unlinkSync(tempPath);
      }

      // Clean up destination file if download failed midway
      if (fs.existsSync(destPath)) {
        fs.unlinkSync(destPath);
      }

      throw new Error(`Failed to download ${url}: ${error.message}`);
    }
  }

  /**
   * Download multiple attachments in parallel
   *
   * @param attachments - Array of attachment URLs and filenames
   * @param destDirectory - Destination directory
   * @param options - Download options
   * @returns Array of attachment metadata
   */
  async downloadAttachments(
    attachments: Array<{ url: string; filename?: string }>,
    destDirectory: string,
    options: DownloadFileOptions = {},
  ): Promise<AttachmentMetadata[]> {
    const results: AttachmentMetadata[] = [];

    // Download files sequentially to avoid overwhelming the service
    // Parallel downloads could trigger rate limiting or timeouts
    for (const attachment of attachments) {
      try {
        const metadata = await this.downloadAttachment(
          attachment.url,
          destDirectory,
          attachment.filename,
          options,
        );
        results.push(metadata);
      } catch (error: any) {
        console.error(`Failed to download ${attachment.url}: ${error.message}`);
        // Continue with other attachments even if one fails
        // Store metadata without the file
        const filename = attachment.filename || extractFilenameFromUrl(attachment.url);
        results.push({
          filename,
          path: `attachments/[FAILED]/${filename}`,
          type: getMimeTypeFromExtension(filename),
          size: 0,
          url: attachment.url,
          downloadedAt: new Date().toISOString(),
        });
      }
    }

    return results;
  }
}

// =============================================================================
// Exports
// =============================================================================

export { getMimeTypeFromExtension, extractFilenameFromUrl, computeSha256, generateUniqueFilename };
