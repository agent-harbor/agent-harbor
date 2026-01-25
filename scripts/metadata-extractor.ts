/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * Metadata Extraction Utilities
 *
 * Common patterns and utilities for extracting AI reasoning, sources, and citations
 * from chat messages across different AI services.
 *
 * This module provides reusable detection strategies that can be composed
 * by service-specific adapters.
 */

import type { Locator, Page } from 'playwright';
import type { SourceReference, Citation, ToolInvocation } from './chat-export-interfaces';

// =============================================================================
// Thinking/Reasoning Detection
// =============================================================================

/**
 * Common patterns for thinking/reasoning indicators
 * Services use different text and UI elements to show AI reasoning
 */
export const THINKING_INDICATORS = {
  /** Text patterns that indicate thinking/reasoning sections */
  textPatterns: [
    'thinking',
    'reasoning',
    'thought process',
    'let me think',
    'analyzing',
    'considering',
    'processing',
  ],

  /** Button/link text that reveals thinking content */
  expandButtons: [
    'show thinking',
    'view thinking',
    'see reasoning',
    'expand thinking',
    'thinking',
    'reasoning',
  ],

  /** CSS class patterns (partial matches) */
  classPatterns: ['thinking', 'reasoning', 'thought', 'chain-of-thought', 'cot'],

  /** Data attribute patterns */
  dataAttributes: ['data-thinking', 'data-reasoning', 'data-thought-process'],
};

/**
 * Try to find and extract thinking/reasoning content from a message element
 *
 * Strategy:
 * 1. Check for expandable thinking sections (buttons/links)
 * 2. Look for thinking indicators in DOM
 * 3. Extract text content
 * 4. Return undefined if nothing found
 *
 * @param page - Playwright page
 * @param messageElement - Message DOM element
 * @returns Thinking text or undefined
 */
export async function extractThinking(
  page: Page,
  messageElement: Locator,
): Promise<string | undefined> {
  try {
    // Strategy 1: Look for expandable thinking sections
    // Many services hide thinking by default and require clicking to reveal
    const thinkingButtons = await findThinkingButtons(messageElement);

    if (thinkingButtons.length > 0) {
      // Try clicking the first button to reveal thinking content
      const button = thinkingButtons[0];

      try {
        // Check if button is visible and clickable
        const isVisible = await button.isVisible();
        if (isVisible) {
          await button.click({ timeout: 2000 });
          // Wait for content to load
          await page.waitForTimeout(500);
        }
      } catch (error) {
        // Click failed - button might be disabled or content already visible
        console.debug('Failed to click thinking button:', error);
      }
    }

    // Strategy 2: Look for thinking content in DOM
    // Try different selectors in order of specificity
    const thinkingContent = await findThinkingContent(messageElement);

    if (thinkingContent) {
      return thinkingContent.trim();
    }

    return undefined;
  } catch (error) {
    console.error('Error extracting thinking:', error);
    return undefined;
  }
}

/**
 * Find buttons/links that reveal thinking content
 */
async function findThinkingButtons(messageElement: Locator): Promise<Locator[]> {
  const selectors = [
    // Button with "Thinking" or similar text
    ...THINKING_INDICATORS.expandButtons.map(text => `button:has-text("${text}")`),
    ...THINKING_INDICATORS.expandButtons.map(text => `a:has-text("${text}")`),

    // Buttons with thinking-related aria labels
    'button[aria-label*="thinking" i]',
    'button[aria-label*="reasoning" i]',

    // Data attributes
    ...THINKING_INDICATORS.dataAttributes.map(attr => `button[${attr}]`),
    ...THINKING_INDICATORS.dataAttributes.map(attr => `a[${attr}]`),
  ];

  const buttons: Locator[] = [];

  for (const selector of selectors) {
    try {
      const elements = await messageElement.locator(selector).all();
      buttons.push(...elements);
    } catch {
      // Selector failed, continue
    }
  }

  return buttons;
}

/**
 * Find thinking content in DOM
 */
async function findThinkingContent(messageElement: Locator): Promise<string | undefined> {
  // Try different strategies to find thinking content

  // Strategy 1: Look for elements with thinking-related classes
  for (const pattern of THINKING_INDICATORS.classPatterns) {
    try {
      const element = messageElement.locator(`[class*="${pattern}" i]`).first();
      const count = await element.count();
      if (count > 0) {
        const text = await element.textContent();
        if (text && text.trim()) {
          return text;
        }
      }
    } catch {
      // Continue to next pattern
    }
  }

  // Strategy 2: Look for elements with thinking-related data attributes
  for (const attr of THINKING_INDICATORS.dataAttributes) {
    try {
      const element = messageElement.locator(`[${attr}]`).first();
      const count = await element.count();
      if (count > 0) {
        const text = await element.textContent();
        if (text && text.trim()) {
          return text;
        }
      }
    } catch {
      // Continue to next attribute
    }
  }

  // Strategy 3: Look for sections with thinking-related headings
  try {
    const headings = await messageElement.locator('h1, h2, h3, h4, h5, h6').all();
    for (const heading of headings) {
      const headingText = (await heading.textContent())?.toLowerCase() || '';
      if (THINKING_INDICATORS.textPatterns.some(pattern => headingText.includes(pattern))) {
        // Found a thinking heading, get the next sibling or parent content
        const content = await heading.evaluate(el => {
          // Try to get next sibling
          const next = el.nextElementSibling;
          if (next) {
            return next.textContent || '';
          }
          // Try to get parent content
          const parent = el.parentElement;
          if (parent) {
            return parent.textContent || '';
          }
          return '';
        });

        if (content.trim()) {
          return content;
        }
      }
    }
  } catch {
    // Continue to next strategy
  }

  return undefined;
}

// =============================================================================
// Source/Citation Detection
// =============================================================================

/**
 * Common patterns for source/citation indicators
 */
export const SOURCE_INDICATORS = {
  /** Text patterns that indicate source sections */
  textPatterns: ['sources', 'references', 'citations', 'see also', 'links'],

  /** Button/link text that reveals sources */
  expandButtons: ['show sources', 'view sources', 'see sources', 'sources', 'references'],

  /** CSS class patterns */
  classPatterns: ['source', 'reference', 'citation', 'cite'],

  /** Data attributes */
  dataAttributes: ['data-source', 'data-reference', 'data-citation'],
};

/**
 * Citation number patterns
 * Matches [1], (1), ¹, etc.
 */
export const CITATION_PATTERNS = {
  /** Numbered citations in square brackets: [1], [2], etc. */
  squareBrackets: /\[(\d+)\]/g,

  /** Numbered citations in parentheses: (1), (2), etc. */
  parentheses: /\((\d+)\)/g,

  /** Superscript numbers: ¹, ², ³, etc. */
  superscript: /[¹²³⁴⁵⁶⁷⁸⁹⁰]+/g,
};

/**
 * Extract sources/references from a message element
 *
 * @param page - Playwright page
 * @param messageElement - Message DOM element
 * @returns Array of source references
 */
export async function extractSources(
  page: Page,
  messageElement: Locator,
): Promise<SourceReference[]> {
  const sources: SourceReference[] = [];

  try {
    // Strategy 1: Look for source buttons/links
    const sourceButtons = await findSourceButtons(messageElement);

    if (sourceButtons.length > 0) {
      // Try clicking to reveal sources
      const button = sourceButtons[0];

      try {
        const isVisible = await button.isVisible();
        if (isVisible) {
          await button.click({ timeout: 2000 });
          await page.waitForTimeout(500);
        }
      } catch (error) {
        console.debug('Failed to click source button:', error);
      }
    }

    // Strategy 2: Look for source links in message
    const sourceLinks = await findSourceLinks(messageElement);
    sources.push(...sourceLinks);

    // Strategy 3: Look for numbered citations
    const citations = await findNumberedCitations(messageElement);
    sources.push(...citations);

    // Remove duplicates by URL
    const uniqueSources = Array.from(new Map(sources.map(s => [s.url, s])).values());

    return uniqueSources;
  } catch (error) {
    console.error('Error extracting sources:', error);
    return sources;
  }
}

/**
 * Find buttons/links that reveal sources
 */
async function findSourceButtons(messageElement: Locator): Promise<Locator[]> {
  const selectors = [
    // Buttons with "Sources" or similar text
    ...SOURCE_INDICATORS.expandButtons.map(text => `button:has-text("${text}")`),
    ...SOURCE_INDICATORS.expandButtons.map(text => `a:has-text("${text}")`),

    // Buttons with source-related aria labels
    'button[aria-label*="source" i]',
    'button[aria-label*="reference" i]',

    // Data attributes
    ...SOURCE_INDICATORS.dataAttributes.map(attr => `button[${attr}]`),
    ...SOURCE_INDICATORS.dataAttributes.map(attr => `a[${attr}]`),
  ];

  const buttons: Locator[] = [];

  for (const selector of selectors) {
    try {
      const elements = await messageElement.locator(selector).all();
      buttons.push(...elements);
    } catch {
      // Continue
    }
  }

  return buttons;
}

/**
 * Find source links in message
 */
async function findSourceLinks(messageElement: Locator): Promise<SourceReference[]> {
  const sources: SourceReference[] = [];

  try {
    // Look for links in source sections
    const sourceContainers = await messageElement
      .locator('[class*="source" i], [class*="reference" i], [class*="citation" i]')
      .all();

    for (const container of sourceContainers) {
      const links = await container.locator('a[href]').all();

      for (const link of links) {
        const href = await link.getAttribute('href');
        if (!href || href.startsWith('#') || href.startsWith('javascript:')) {
          continue;
        }

        const title = (await link.textContent())?.trim() || undefined;
        const ariaLabel = await link.getAttribute('aria-label');

        sources.push({
          url: href,
          title: title || ariaLabel || undefined,
        });
      }
    }

    // Also look for links with citation numbers
    const citationLinks = await messageElement.locator('a[href][data-citation]').all();

    for (const link of citationLinks) {
      const href = await link.getAttribute('href');
      if (!href) continue;

      const citation = await link.getAttribute('data-citation');
      const position = citation ? parseInt(citation, 10) : undefined;

      sources.push({
        url: href,
        title: (await link.textContent())?.trim() || undefined,
        position: position || undefined,
      });
    }
  } catch (error) {
    console.error('Error finding source links:', error);
  }

  return sources;
}

/**
 * Find numbered citations and extract sources
 */
async function findNumberedCitations(messageElement: Locator): Promise<SourceReference[]> {
  const sources: SourceReference[] = [];

  try {
    // Look for ordered lists (common for citations)
    const lists = await messageElement.locator('ol').all();

    for (const list of lists) {
      const items = await list.locator('li').all();

      for (let i = 0; i < items.length; i++) {
        const item = items[i];
        const links = await item.locator('a[href]').all();

        if (links.length > 0) {
          const link = links[0];
          const href = await link.getAttribute('href');
          if (!href) continue;

          const title = (await link.textContent())?.trim();
          const snippet = (await item.textContent())?.trim();

          sources.push({
            url: href,
            title: title || undefined,
            snippet: snippet || undefined,
            position: i + 1,
          });
        }
      }
    }

    // Look for numbered links (e.g., [1], [2])
    const allLinks = await messageElement.locator('a[href]').all();

    for (const link of allLinks) {
      const text = (await link.textContent())?.trim() || '';
      const match = text.match(/^\[(\d+)\]$/);

      if (match) {
        const position = parseInt(match[1], 10);
        const href = await link.getAttribute('href');
        if (!href) continue;

        sources.push({
          url: href,
          position,
        });
      }
    }
  } catch (error) {
    console.error('Error finding numbered citations:', error);
  }

  return sources;
}

/**
 * Extract inline citations from message content
 *
 * @param content - Message content text
 * @returns Array of citations with positions
 */
export function extractInlineCitations(content: string): Citation[] {
  const citations: Citation[] = [];

  // Extract square bracket citations [1], [2], etc.
  let match: RegExpExecArray | null;
  const regex = new RegExp(CITATION_PATTERNS.squareBrackets);

  while ((match = regex.exec(content)) !== null) {
    const position = match.index;
    const citationNumber = parseInt(match[1], 10);

    citations.push({
      text: match[0],
      source: citationNumber - 1, // Convert to 0-based index
      position,
    });
  }

  return citations;
}

// =============================================================================
// Search Query Detection
// =============================================================================

/**
 * Extract search queries from message metadata
 *
 * Some services show the search queries used to find information.
 * These may be in thinking sections or separate indicators.
 *
 * @param page - Playwright page
 * @param messageElement - Message DOM element
 * @returns Array of search query strings
 */
export async function extractSearchQueries(page: Page, messageElement: Locator): Promise<string[]> {
  const queries: string[] = [];

  try {
    // Strategy 1: Look for "Searching for..." or similar text
    const searchIndicators = await messageElement
      .locator(':has-text("Searching for"), :has-text("Searched for"), :has-text("Search query")')
      .all();

    for (const indicator of searchIndicators) {
      const text = (await indicator.textContent())?.trim();
      if (text) {
        // Extract query from text (e.g., "Searching for: X" -> "X")
        const queryMatch = text.match(/(?:searching|searched|query).*?[:\\-]\s*(.+)/i);
        if (queryMatch) {
          queries.push(queryMatch[1].trim());
        }
      }
    }

    // Strategy 2: Look for search query data attributes
    const searchElements = await messageElement.locator('[data-search-query]').all();

    for (const element of searchElements) {
      const query = await element.getAttribute('data-search-query');
      if (query) {
        queries.push(query);
      }
    }
  } catch (error) {
    console.error('Error extracting search queries:', error);
  }

  return queries;
}

// =============================================================================
// Tool Invocation Detection
// =============================================================================

/**
 * Extract tool invocations from message
 *
 * Some services show when tools were used (web search, calculator, code interpreter).
 *
 * @param page - Playwright page
 * @param messageElement - Message DOM element
 * @returns Array of tool invocations
 */
export async function extractToolInvocations(
  page: Page,
  messageElement: Locator,
): Promise<ToolInvocation[]> {
  const tools: ToolInvocation[] = [];

  try {
    // Strategy 1: Look for tool indicators (icons, badges, etc.)
    const toolIndicators = [
      { selector: '[data-tool="web_search"]', name: 'web_search' },
      { selector: '[data-tool="calculator"]', name: 'calculator' },
      { selector: '[data-tool="python"]', name: 'python' },
      { selector: '[data-tool="code_interpreter"]', name: 'code_interpreter' },
    ];

    for (const { selector, name } of toolIndicators) {
      const elements = await messageElement.locator(selector).all();

      for (const element of elements) {
        const input = await element.getAttribute('data-tool-input');
        const output = await element.getAttribute('data-tool-output');

        tools.push({
          name,
          input: input ? JSON.parse(input) : undefined,
          output: output ? JSON.parse(output) : undefined,
        });
      }
    }

    // Strategy 2: Look for tool usage text indicators
    const toolTextPatterns = [
      { pattern: /used web search/i, name: 'web_search' },
      { pattern: /used calculator/i, name: 'calculator' },
      { pattern: /ran python code/i, name: 'python' },
      { pattern: /code interpreter/i, name: 'code_interpreter' },
    ];

    const messageText = (await messageElement.textContent())?.trim() || '';

    for (const { pattern, name } of toolTextPatterns) {
      if (pattern.test(messageText)) {
        tools.push({ name });
      }
    }
  } catch (error) {
    console.error('Error extracting tool invocations:', error);
  }

  return tools;
}

// =============================================================================
// Utility Functions
// =============================================================================

/**
 * Wait for and expand collapsible content
 *
 * Many services hide metadata in collapsible sections.
 * This utility tries to expand them.
 *
 * @param page - Playwright page
 * @param messageElement - Message element
 * @param buttonSelectors - Selectors for expand buttons
 */
export async function expandCollapsibleContent(
  page: Page,
  messageElement: Locator,
  buttonSelectors: string[],
): Promise<void> {
  for (const selector of buttonSelectors) {
    try {
      const buttons = await messageElement.locator(selector).all();

      for (const button of buttons) {
        const isVisible = await button.isVisible();
        if (isVisible) {
          await button.click({ timeout: 1000 });
          await page.waitForTimeout(300);
        }
      }
    } catch {
      // Continue to next selector
    }
  }
}

/**
 * Clean and normalize extracted text
 *
 * Removes extra whitespace, normalizes line breaks, etc.
 *
 * @param text - Raw text
 * @returns Cleaned text
 */
export function cleanText(text: string): string {
  return text
    .replace(/\s+/g, ' ') // Collapse whitespace
    .replace(/\n\s+/g, '\n') // Clean line breaks
    .trim();
}
