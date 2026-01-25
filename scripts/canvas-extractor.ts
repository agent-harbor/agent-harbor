/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * Canvas/Artifacts Extraction Utilities
 *
 * Provides utilities for extracting, managing, and storing Canvas/Artifact documents
 * from chat services like ChatGPT Canvas and Claude Artifacts.
 *
 * Canvas/Artifacts are secondary documents created alongside chat conversations:
 * - ChatGPT Canvas: Side-by-side editing interface for text/code with version control
 * - Claude Artifacts: Interactive elements (React, HTML, Mermaid diagrams, etc.)
 *
 * Storage structure follows Maildir architecture:
 * chat-exports/{service}/cur/canvas/{chatid}/canvas-001.md
 *
 * References:
 * - ChatGPT Canvas: https://openai.com/index/introducing-canvas/
 * - Claude Artifacts: https://support.claude.com/en/articles/9487310-what-are-artifacts-and-how-do-i-use-them
 */

import * as fs from 'fs';
import * as path from 'path';
import type { CanvasMetadata, CanvasReference } from './chat-export-interfaces';

/**
 * Mapping of content types to file extensions
 * Used to determine appropriate file extension when saving canvas/artifact files
 */
const TYPE_TO_EXTENSION: Record<string, string> = {
  // Text formats
  markdown: 'md',
  text: 'txt',
  plain: 'txt',

  // Programming languages
  javascript: 'js',
  typescript: 'ts',
  python: 'py',
  java: 'java',
  cpp: 'cpp',
  c: 'c',
  csharp: 'cs',
  go: 'go',
  rust: 'rs',
  ruby: 'rb',
  php: 'php',
  swift: 'swift',
  kotlin: 'kt',
  scala: 'scala',
  r: 'r',
  sql: 'sql',
  shell: 'sh',
  bash: 'sh',
  powershell: 'ps1',

  // Web technologies
  html: 'html',
  css: 'css',
  scss: 'scss',
  sass: 'sass',
  less: 'less',
  jsx: 'jsx',
  tsx: 'tsx',
  react: 'jsx',
  vue: 'vue',

  // Data formats
  json: 'json',
  xml: 'xml',
  yaml: 'yaml',
  yml: 'yml',
  toml: 'toml',
  csv: 'csv',

  // Diagrams and visualization
  mermaid: 'mmd',
  svg: 'svg',
  dot: 'dot',
  graphviz: 'dot',

  // Other
  latex: 'tex',
  matlab: 'm',
};

/**
 * Canvas Extractor Utility
 *
 * Provides methods for:
 * - Converting canvas metadata to file references
 * - Determining file extensions based on content type
 * - Generating unique canvas IDs
 * - Managing version history
 */
// eslint-disable-next-line @typescript-eslint/no-extraneous-class
export class CanvasExtractor {
  /**
   * Get file extension for a given content type
   *
   * @param type - Content type (e.g., "javascript", "markdown", "react")
   * @returns File extension without dot (e.g., "js", "md", "jsx")
   */
  static getExtension(type: string): string {
    const normalizedType = type.toLowerCase().trim();
    return TYPE_TO_EXTENSION[normalizedType] || 'txt';
  }

  /**
   * Generate canvas filename
   *
   * Format: canvas-{index}[-v{version}].{ext}
   * Examples:
   * - canvas-001.md
   * - canvas-001-v2.md
   * - canvas-002.py
   *
   * @param index - Canvas index (1-based)
   * @param type - Content type
   * @param version - Optional version number
   * @returns Filename
   */
  static generateFilename(index: number, type: string, version?: number): string {
    const paddedIndex = String(index).padStart(3, '0');
    const ext = this.getExtension(type);
    const versionSuffix = version && version > 1 ? `-v${version}` : '';
    return `canvas-${paddedIndex}${versionSuffix}.${ext}`;
  }

  /**
   * Generate canvas ID
   *
   * Format: canvas-{index}
   * Example: canvas-001
   *
   * @param index - Canvas index (1-based)
   * @returns Canvas ID
   */
  static generateCanvasId(index: number): string {
    const paddedIndex = String(index).padStart(3, '0');
    return `canvas-${paddedIndex}`;
  }

  /**
   * Convert CanvasMetadata to CanvasReference
   *
   * Creates a reference object that can be stored in ChatMessage.canvas
   * This includes the relative path where the canvas file will be stored.
   *
   * @param metadata - Canvas metadata extracted from message
   * @param chatId - Chat ID for organizing files
   * @param index - Canvas index for this chat (1-based)
   * @returns Canvas reference for message metadata
   */
  static toReference(metadata: CanvasMetadata, chatId: string, index: number): CanvasReference {
    const canvasId = metadata.id || this.generateCanvasId(index);
    const version = metadata.version || 1;
    const filename = this.generateFilename(index, metadata.type, version);
    const relativePath = `canvas/${chatId}/${filename}`;

    const reference: CanvasReference = {
      id: canvasId,
      type: metadata.type,
      path: relativePath,
    };

    // Add version history if available
    if (version > 1) {
      reference.versions = [];
      for (let v = 1; v <= version; v++) {
        const versionFilename = this.generateFilename(index, metadata.type, v);
        reference.versions.push({
          version: v,
          path: `canvas/${chatId}/${versionFilename}`,
        });
      }
    }

    return reference;
  }

  /**
   * Save canvas content to file
   *
   * Creates the canvas directory structure if needed and writes the content.
   * Follows Maildir structure: {baseDir}/{service}/cur/canvas/{chatId}/
   *
   * @param baseDir - Base export directory (e.g., "chat-exports")
   * @param service - Service name (e.g., "ChatGPT", "Claude")
   * @param chatId - Chat ID
   * @param metadata - Canvas metadata with content
   * @param index - Canvas index (1-based)
   * @returns Relative path to saved file
   */
  static saveCanvas(
    baseDir: string,
    service: string,
    chatId: string,
    metadata: CanvasMetadata,
    index: number,
  ): string {
    // Determine version
    const version = metadata.version || 1;

    // Generate filename
    const filename = this.generateFilename(index, metadata.type, version);

    // Build full directory path
    const canvasDir = path.join(baseDir, service, 'cur', 'canvas', chatId);

    // Ensure directory exists
    if (!fs.existsSync(canvasDir)) {
      fs.mkdirSync(canvasDir, { recursive: true });
    }

    // Write content to file
    const filepath = path.join(canvasDir, filename);
    fs.writeFileSync(filepath, metadata.content, 'utf-8');

    // Return relative path (relative to service directory)
    return `canvas/${chatId}/${filename}`;
  }

  /**
   * Save multiple canvas documents for a chat
   *
   * Processes an array of canvas metadata and saves each to disk.
   * Returns an array of references that can be linked to messages.
   *
   * @param baseDir - Base export directory
   * @param service - Service name
   * @param chatId - Chat ID
   * @param canvases - Array of canvas metadata
   * @returns Array of canvas references
   */
  static saveMultiple(
    baseDir: string,
    service: string,
    chatId: string,
    canvases: CanvasMetadata[],
  ): CanvasReference[] {
    const references: CanvasReference[] = [];

    for (let i = 0; i < canvases.length; i++) {
      const index = i + 1; // 1-based indexing
      const metadata = canvases[i];

      // Save to disk
      this.saveCanvas(baseDir, service, chatId, metadata, index);

      // Create reference
      const reference = this.toReference(metadata, chatId, index);
      references.push(reference);
    }

    return references;
  }

  /**
   * Check if a message element contains canvas/artifact indicators
   *
   * This is a generic helper that checks for common canvas indicators.
   * Service-specific adapters should override with their own detection logic.
   *
   * Common indicators:
   * - "Canvas" or "Artifact" text
   * - "Open in Canvas" button
   * - Artifact preview panel
   * - Code editor interface
   *
   * @param element - DOM element to check (must have innerHTML property)
   * @returns True if element likely contains canvas/artifact
   */
  static hasCanvasIndicators(element: { innerHTML?: string; textContent?: string }): boolean {
    if (!element.innerHTML && !element.textContent) {
      return false;
    }

    const html = element.innerHTML || '';
    const text = element.textContent || '';

    // Check for canvas/artifact keywords (case-insensitive)
    const keywords = [
      'canvas',
      'artifact',
      'open in canvas',
      'view artifact',
      'edit in canvas',
      'preview',
    ];

    const lowerHtml = html.toLowerCase();
    const lowerText = text.toLowerCase();

    return keywords.some(keyword => lowerHtml.includes(keyword) || lowerText.includes(keyword));
  }
}
