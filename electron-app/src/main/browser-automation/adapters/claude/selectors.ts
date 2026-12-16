/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Claude.ai-specific DOM selectors for browser automation.
 * These selectors target the Claude web interface elements using
 * data-testid attributes where available, with fallbacks for stability.
 *
 * Key differences from ChatGPT:
 * - Input is contenteditable (ProseMirror) rather than textarea
 * - Extended thinking with visible thinking section
 * - Artifacts panel for code/documents/React previews
 * - Projects feature for Pro/Max users
 *
 * @see ../docs/Claude.design.md for the historical design.
 * @see milestones/2026-11-19-Cloud-Sessions.milestones.org (LEGACY-M10) for current milestones.
 */

import { selector } from '../selector.js';

/**
 * Core selectors for Claude chat interface.
 * These target the main input, buttons, and message containers.
 */
export const claudeSelectors = {
  /**
   * Main prompt input.
   * Claude uses ProseMirror/contenteditable for the input field.
   */
  // 2026-12-02: `div[contenteditable][role=textbox][data-testid="chat-input"]`
  // (aria-label "Write your prompt to Claude", or "Incognito chat. …").
  input: selector('[data-testid="chat-input"]')
    .withFallback('[data-testid="prompt-textarea"]')
    .withFallback('div[contenteditable="true"][role="textbox"]')
    .withFallback('div[contenteditable="true"]')
    .withFallback('.ProseMirror')
    .withDescription('Main prompt input (contenteditable)'),

  /**
   * Send message button.
   * Appears when text is entered in the input.
   */
  // 2026-12-02: `button[data-testid="chat-input-send"][aria-label="Send message"]`.
  submit: selector('[data-testid="chat-input-send"]')
    .withFallback('[data-testid="send-button"]')
    .withFallback('button[aria-label="Send message"]')
    .withFallback('button[aria-label="Send"]')
    .withFallback('button:has-text("Send")')
    .withDescription('Send message button'),

  /**
   * Stop generation button.
   * Visible only during response streaming.
   */
  stop: selector('[data-testid="stop-button"]')
    .withFallback('[data-testid="chat-input-stop"]')
    .withFallback('button[aria-label="Stop response"]')
    .withFallback('button[aria-label="Stop"]')
    .withDescription('Stop generation button'),

  /**
   * Assistant message container.
   * Contains the response content from Claude.
   */
  // 2026-12-02: `[data-testid="assistant-message"][data-is-streaming]` inside
  // `article[data-perf-row="assistant"]` (see transcript-dom.ts).
  responseContainer: selector('[data-testid="assistant-message"]')
    .withFallback('article[data-perf-row="assistant"]')
    .withFallback('[data-message-role="assistant"]')
    .withDescription('Assistant message container'),

  /**
   * User message element.
   * Contains messages sent by the user.
   */
  userMessage: selector('[data-testid="user-message"]')
    .withFallback('[data-message-role="user"]')
    .withDescription('User message'),

  /**
   * Assistant message element.
   * Contains responses from Claude.
   */
  assistantMessage: selector('[data-testid="assistant-message"]')
    .withFallback('[data-message-role="assistant"]')
    .withDescription('Assistant message'),

  /**
   * System message element.
   * Contains system-level messages.
   */
  systemMessage: selector('[data-message-role="system"]').withDescription('System message'),

  /**
   * Streaming indicator.
   * The stop button's visibility indicates active streaming.
   */
  streamingIndicator: selector('[data-testid="assistant-message"][data-is-streaming="true"]')
    .withFallback('[data-testid="stop-button"]')
    .withFallback('[data-streaming="true"]')
    .withDescription('Streaming indicator (stop button visible = streaming)'),
};

/**
 * Authentication-related selectors for Claude.
 * Used to detect login state and user profile information.
 */
export const claudeAuthSelectors = {
  /**
   * Selectors that indicate the user is logged in.
   * Presence of any of these indicates authenticated state.
   */
  loggedIn: ['[data-testid="user-menu"]', '.user-avatar', '[data-testid="account-menu"]'],

  /**
   * Selectors that indicate the user is NOT logged in.
   * Presence of any of these indicates unauthenticated state.
   */
  loggedOut: [
    '[data-testid="login-with-google"]',
    '[data-testid="email"]',
    '[data-testid="continue"]',
    'button:has-text("Log in")',
    'button:has-text("Sign up")',
  ],

  /**
   * URL for the settings page.
   * Used for login verification.
   */
  settingsUrl: 'https://claude.ai/settings',

  /**
   * URL for usage statistics.
   */
  usageUrl: 'https://claude.ai/settings/usage',
};

/**
 * Chat history sidebar selectors for Claude.
 * Used to navigate and manage conversation history.
 */
export const claudeHistorySelectors = {
  /**
   * The chat history sidebar container.
   */
  sidebar: selector('[data-testid="conversation-list"]')
    .withFallback('.conversation-sidebar')
    .withFallback('nav.conversation-list')
    .withDescription('Conversation history sidebar'),

  /**
   * Individual chat item in the sidebar.
   * Each represents a conversation.
   * Claude uses /chat/{uuid} URLs.
   */
  chatItem: selector('[data-testid="conversation-item"]')
    .withFallback('a[href^="/chat/"]')
    .withDescription('Individual chat item in sidebar'),

  /**
   * New chat button.
   * Creates a fresh conversation.
   */
  newChat: selector('[data-testid="new-chat-button"]')
    .withFallback('a[href="/new"]')
    .withFallback('button:has-text("New chat")')
    .withDescription('New chat button'),
};

/**
 * Extended thinking selectors for Claude.
 * Used to enable, configure, and observe thinking content.
 * This is a Pro/Max feature.
 */
export const claudeThinkingSelectors = {
  /**
   * Thinking mode toggle button.
   */
  thinkingToggle: '[data-testid="thinking-toggle"]',

  /**
   * Thinking configuration dropdown.
   */
  thinkingDropdown: '[data-testid="thinking-dropdown"]',

  /**
   * Thinking content container.
   * Shows the model's reasoning when thinking is enabled.
   */
  thinkingContent: '[data-testid="thinking-content"]',

  /**
   * Thinking section expand button.
   * Collapses/expands the thinking section.
   */
  thinkingExpandButton: 'button:has-text("Thinking")',

  /**
   * Thinking container element.
   */
  thinkingContainer: '.thinking-container',

  /**
   * Budget input for thinking tokens.
   */
  thinkingBudgetInput: '[data-testid="thinking-budget-input"]',
};

/**
 * Artifact selectors for Claude.
 * Artifacts are standalone content pieces (code, documents, React components).
 */
export const claudeArtifactSelectors = {
  /**
   * Artifact panel (right-side panel for viewing artifacts).
   */
  panel: '[data-testid="artifact-panel"]',

  /**
   * Individual artifact container.
   */
  container: '[data-testid="artifact-container"]',

  /**
   * Artifact content area.
   */
  content: '[data-testid="artifact-content"]',

  /**
   * Artifact title element.
   */
  title: '[data-testid="artifact-title"]',

  /**
   * Run button for executable artifacts (React, HTML).
   */
  runButton: '[data-testid="artifact-run"]',

  /**
   * Copy button for artifact content.
   */
  copyButton: '[data-testid="artifact-copy"]',

  /**
   * Download button for artifacts.
   */
  downloadButton: '[data-testid="artifact-download"]',
};

/**
 * Feature toggle and model selection selectors for Claude.
 * Used to enable/disable features and select AI models.
 */
export const claudeFeatureSelectors = {
  /**
   * Composer "+" button (2026-12-02: `[data-testid="chat-input-attach"]`,
   * aria-label "Add files, connectors, and more"). Its menu holds Research.
   */
  composerPlusButton:
    '[data-testid="chat-input-attach"], button[aria-label="Add files, connectors, and more"]',

  /**
   * Research toggle inside the "+" menu (2026-12-02:
   * `[role="menuitemcheckbox"][data-testid="add-menu-research"]`, text "Research").
   */
  researchToggle: '[data-testid="add-menu-research"]',

  /**
   * Model/effort menu button (2026-12-02: `[data-testid="model-selector-dropdown"]`,
   * aria-label "Model: Opus 5.5 Medium"). Its menu lists the models as
   * `menuitemradio` rows and an "Effort" submenu (Low · Medium · High · Extra · Max).
   */
  modelEffortButton: '[data-testid="model-selector-dropdown"]',

  /**
   * Model selector dropdown button.
   * Opens the model selection menu.
   */
  modelSelector: '[data-testid="model-selector"]',

  /**
   * Model option for Claude Opus.
   */
  modelOptionOpus: '[data-testid="model-option-opus"]',

  /**
   * Model option for Claude Sonnet.
   */
  modelOptionSonnet: '[data-testid="model-option-sonnet"]',

  /**
   * Model option for Claude Haiku.
   */
  modelOptionHaiku: '[data-testid="model-option-haiku"]',

  /**
   * File upload button.
   */
  uploadButton: '[data-testid="upload-button"]',

  /**
   * File input element for uploads.
   */
  fileInput: 'input[type="file"]',

  /**
   * Project selector dropdown button.
   * Used to select which project the conversation belongs to.
   */
  projectSelector: '[data-testid="project-selector"]',

  /**
   * Project list container.
   */
  projectList: '[data-testid="project-list"]',

  /**
   * Individual project item in the project list.
   */
  projectItem: '[data-testid="project-item"]',

  /**
   * Web search toggle button.
   */
  webSearchToggle: 'button:has-text("Web")',
};

/**
 * Export/privacy settings selectors for Claude.
 */
export const claudeExportSelectors = {
  /**
   * Export button on the privacy settings page.
   */
  exportButton: 'button:has-text("Export")',

  /**
   * Request export button.
   */
  requestExportButton: '[data-testid="request-export-button"]',

  /**
   * Export settings page indicator.
   */
  exportSettingsPage: '[data-testid="privacy-settings"]',
};
