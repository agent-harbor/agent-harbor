/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Shared file APIs — enriched file reads with AGENTS.md policy injection
 * and @ah-guides frontmatter resolution.
 *
 * When reading a file, this module automatically discovers AGENTS.md
 * policy files in parent directories and referenced guides from the
 * file's header comment, wrapping all content in XML tags for context.
 */

import * as fs from 'node:fs/promises';
import * as path from 'node:path';
import { ContextTracker, type ContextFileEntry } from './context-tracker.js';
import { findAgentsMdFiles, extractGuideReferences } from './agents-md.js';

export interface FileApisConfig {
  workspaceRoot: string;
  allowedRoots: string[];
  contextTracker: ContextTracker;
  /** Callback for emitting ContextFiles events */
  onContextChange?: ((files: ContextFileEntry[]) => void) | undefined;
}

/**
 * Wrap file contents in an XML tag for context injection.
 */
function wrapFileContents(relativePath: string, content: string, relevancy: string): string {
  return `<file-contents path="${escapeXmlAttr(relativePath)}" relevancy="${escapeXmlAttr(relevancy)}">\n${content}\n</file-contents>`;
}

function escapeXmlAttr(s: string): string {
  return s
    .replace(/&/g, '&amp;')
    .replace(/"/g, '&quot;')
    .replace(/</g, '&lt;')
    .replace(/>/g, '&gt;');
}

/**
 * Read a file with AGENTS.md context enrichment.
 *
 * When reading a file:
 * 1. Discovers AGENTS.md files in parent directories
 * 2. Parses @ah-guides references from the file's header comment
 * 3. Loads referenced guides
 * 4. Wraps everything in <file-contents> XML tags
 * 5. Deduplicates files already in context
 */
export async function enrichedRead(filePath: string, config: FileApisConfig): Promise<string> {
  const resolvedPath = resolvePath(filePath, config.workspaceRoot, config.allowedRoots);
  const content = await fs.readFile(resolvedPath, 'utf-8');
  const relativePath = path.relative(config.workspaceRoot, resolvedPath);

  const parts: string[] = [];

  // 1. Find and inject AGENTS.md files from parent directories
  const agentsMdPaths = await findAgentsMdFiles(resolvedPath, config.workspaceRoot);
  for (const mdPath of agentsMdPaths) {
    const mdContent = await fs.readFile(mdPath, 'utf-8');
    const mdRelative = path.relative(config.workspaceRoot, mdPath);
    const mdDir = path.dirname(mdRelative);

    if (config.contextTracker.track(mdRelative, mdContent, 'agents_md')) {
      parts.push(
        wrapFileContents(
          mdRelative,
          mdContent,
          `Strict repository development policies for directory ${mdDir}/`,
        ),
      );
    }
  }

  // 2. Parse @ah-dev-guide and @ah-spec from the file's header comment
  const refs = extractGuideReferences(content, filePath);

  for (const guideRef of refs.devGuides) {
    try {
      const guidePath = path.resolve(config.workspaceRoot, guideRef);
      const guideContent = await fs.readFile(guidePath, 'utf-8');
      const guideRelative = path.relative(config.workspaceRoot, guidePath);

      if (config.contextTracker.track(guideRelative, guideContent, 'referenced_guide')) {
        parts.push(
          wrapFileContents(guideRelative, guideContent, `Development guide for ${relativePath}`),
        );
      }
    } catch {
      // Guide file not found — skip silently
    }
  }

  for (const specRef of refs.specs) {
    try {
      const specPath = path.resolve(config.workspaceRoot, specRef);
      const specContent = await fs.readFile(specPath, 'utf-8');
      const specRelative = path.relative(config.workspaceRoot, specPath);

      if (config.contextTracker.track(specRelative, specContent, 'referenced_guide')) {
        parts.push(
          wrapFileContents(specRelative, specContent, `Specification for ${relativePath}`),
        );
      }
    } catch {
      // Spec file not found — skip silently
    }
  }

  // 3. Add the requested file itself
  config.contextTracker.track(relativePath, content, 'requested');
  parts.push(wrapFileContents(relativePath, content, 'Requested file'));

  // 4. Notify about context changes
  if (config.onContextChange) {
    config.onContextChange(config.contextTracker.getIncludedFiles());
  }

  return parts.join('\n\n');
}

function resolvePath(p: string, root: string, allowedRoots: string[]): string {
  const resolved = path.resolve(root, p);
  const isAllowed = allowedRoots.some(r => resolved === r || resolved.startsWith(r + path.sep));
  if (!isAllowed) {
    throw new Error(
      `Path access denied: ${p} resolves to ${resolved} which is outside allowed roots`,
    );
  }
  return resolved;
}
