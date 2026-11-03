/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * xAI Grok-specific DOM selectors for browser automation.
 * These selectors target the Grok web interface elements using
 * data-testid attributes where available, with fallbacks for stability.
 *
 * Key differences from ChatGPT/Claude/Gemini:
 * - Uses X (Twitter) authentication for login
 * - Input is contenteditable div with aria-label "Ask Grok anything"
 * - Think Mode toggle for extended reasoning
 * - DeepSearch for comprehensive web search
 * - Grok Imagine for image/video generation (Premium)
 * - Real-time X/Twitter data integration
 * - URL structure: /chat/{id} for conversations, /imagine for image generation
 *
 * @see Grok.status.md for the full selector specification
 */

import { selector } from '../selector.js';

/**
 * Core selectors for Grok chat interface.
 * These target the main input, buttons, and message containers.
 */
export const grokSelectors = {
  /**
   * Main prompt input.
   * Grok uses a contenteditable div with aria-label for the input field.
   */
  input: selector('div[role="textbox"][aria-label="Ask Grok anything"]')
    .withFallback('div[role="combobox"][aria-label="Ask Grok anything"]')
    .withFallback('[contenteditable="true"]')
    .withFallback('[data-testid="prompt-textarea"]')
    .withDescription('Main prompt input (contenteditable)'),

  /**
   * Send message button.
   * Appears when text is entered in the input.
   */
  submit: selector('button[aria-label="Submit"]')
    .withFallback('[data-testid="send-button"]')
    .withFallback('button[type="submit"]')
    .withFallback('button:has-text("Submit")')
    .withDescription('Submit message button'),

  /**
   * Stop generation button.
   * Visible only during response streaming.
   */
  stop: selector('button[aria-label="Stop"]')
    .withFallback('[data-testid="stop-button"]')
    .withDescription('Stop generation button'),

  /**
   * Assistant message container.
   * Contains the response content from Grok.
   */
  responseContainer: selector('[data-message-role="assistant"]')
    .withFallback('[data-testid="assistant-message"]')
    .withFallback('.grok-response')
    .withFallback('[data-testid="response-container"]')
    .withDescription('Grok response container'),

  /**
   * User message element.
   * Contains messages sent by the user.
   */
  userMessage: selector('[data-message-role="user"]')
    .withFallback('[data-testid="user-message"]')
    .withDescription('User message'),

  /**
   * Assistant message element.
   * Contains responses from Grok.
   */
  assistantMessage: selector('[data-message-role="assistant"]')
    .withFallback('[data-testid="assistant-message"]')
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
  streamingIndicator: selector('button[aria-label="Stop"]')
    .withFallback('[data-streaming="true"]')
    .withDescription('Streaming indicator (stop button visible = streaming)'),
};

/**
 * Authentication-related selectors for Grok.
 * Uses X (Twitter) authentication indicators.
 */
export const grokAuthSelectors = {
  /**
   * Selectors that indicate the user is logged in.
   * Presence of any of these indicates authenticated state via X (Twitter) account.
   * The X profile image appears when logged in.
   */
  loggedIn: [
    'img[src*="pbs.twimg.com"]', // X profile image
    '[data-testid="user-avatar"]',
    '[data-testid="user-menu"]',
    'button[aria-label*="Account"]',
  ],

  /**
   * Selectors that indicate the user is NOT logged in.
   * Presence of any of these indicates unauthenticated state.
   */
  loggedOut: [
    'a[href="/sign-in"]',
    'a[href="/sign-up"]',
    'button:has-text("Sign in")',
    'button:has-text("Log in")',
    '[data-testid="sign-in-button"]',
  ],

  /**
   * URL for the sign-in page.
   */
  signInUrl: 'https://grok.com/sign-in',

  /**
   * URL for the settings page.
   */
  settingsUrl: 'https://grok.com/settings',
};

/**
 * Chat history sidebar selectors for Grok.
 * Used to navigate and manage conversation history.
 */
export const grokHistorySelectors = {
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
   * Grok uses /chat/{id} or /c/{id} URLs.
   */
  chatItem: selector('[data-testid="conversation-item"]')
    .withFallback('a[href^="/chat/"]')
    .withFallback('a[href^="/c/"]')
    .withDescription('Individual chat item in sidebar'),

  /**
   * New chat button.
   * Creates a fresh conversation.
   */
  newChat: selector('[data-testid="new-chat-button"]')
    .withFallback('[data-testid="new-chat"]')
    .withFallback('a[href="/"]')
    .withFallback('button:has-text("New chat")')
    .withDescription('New chat button'),
};

/**
 * Model selection selectors for Grok.
 * Grok offers Auto, Grok 2, Grok 3, and Grok 4 models.
 */
export const grokModelSelectors = {
  /**
   * Model selector dropdown button.
   * Opens the model selection menu.
   */
  modelSelect: 'button[aria-label="Model select"]',

  /**
   * Model selector button (shows current model).
   */
  modelButton: '[data-testid="model-selector"]',

  /**
   * Auto mode option.
   */
  modelAuto: '[data-testid="model-option-auto"]',

  /**
   * Grok 2 model option.
   */
  modelGrok2: '[data-testid="model-option-grok-2"]',

  /**
   * Grok 3 model option.
   */
  modelGrok3: '[data-testid="model-option-grok-3"]',

  /**
   * Grok 4 model option.
   */
  modelGrok4: '[data-testid="model-option-grok-4"]',
};

/**
 * Think Mode selectors for Grok.
 * Think Mode enables extended reasoning with step-by-step thinking process.
 * This is similar to Claude's extended thinking feature.
 */
export const grokThinkingSelectors = {
  /**
   * Think Mode toggle button.
   */
  thinkModeToggle: 'button[aria-label="Think mode"]',

  /**
   * Thinking indicator shown during reasoning.
   */
  thinkingIndicator: '[data-testid="thinking-indicator"]',

  /**
   * Thinking content container.
   * Shows the model's reasoning when Think Mode is enabled.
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
};

/**
 * DeepSearch selectors for Grok.
 * DeepSearch provides comprehensive web search with multi-source citations.
 */
export const grokDeepsearchSelectors = {
  /**
   * DeepSearch toggle button.
   */
  deepsearchToggle: 'button[aria-label="DeepSearch"]',

  /**
   * Search sources container.
   * Shows sources found during DeepSearch.
   */
  searchSources: '[data-testid="search-sources"]',

  /**
   * Individual search source item.
   */
  searchSourceItem: '[data-testid="search-source-item"]',

  /**
   * Citation container.
   */
  citationContainer: '[data-testid="citation-container"]',

  /**
   * Individual citation link.
   */
  citationLink: '[data-testid="citation-link"]',
};

/**
 * Grok Imagine selectors.
 * Grok Imagine is used for image and video generation (Premium feature).
 */
export const grokImagineSelectors = {
  /**
   * Imagine button/link to navigate to image generation.
   */
  imagineButton: 'a[href="/imagine"]',

  /**
   * Imagine prompt input.
   */
  imagineInput: '[data-testid="imagine-prompt"]',

  /**
   * Generate image button.
   */
  generateButton: '[data-testid="generate-image-button"]',

  /**
   * Generated image container.
   */
  imageContainer: '[data-testid="generated-image"]',

  /**
   * Image result with URL.
   */
  imageResult: '[data-testid="image-result"]',

  /**
   * Style selector for image generation.
   */
  styleSelector: '[data-testid="image-style-selector"]',

  /**
   * Aspect ratio selector.
   */
  aspectRatioSelector: '[data-testid="aspect-ratio-selector"]',
};

/**
 * Feature toggle selectors for Grok.
 * Used to enable/disable various features.
 */
export const grokFeatureSelectors = {
  /**
   * Model selection button.
   */
  modelSelect: 'button[aria-label="Model select"]',

  /**
   * Think Mode toggle button.
   */
  thinkModeToggle: 'button[aria-label="Think mode"]',

  /**
   * DeepSearch toggle button.
   */
  deepsearchToggle: 'button[aria-label="DeepSearch"]',

  /**
   * Imagine button/link.
   */
  imagineButton: 'a[href="/imagine"]',

  /**
   * Voice mode button.
   */
  voiceModeButton: 'button[aria-label="Enter voice mode"]',

  /**
   * Settings button.
   */
  settingsButton: 'button[aria-label="Settings"]',

  /**
   * Attach file button.
   */
  attachButton: 'button[aria-label="Attach"]',

  /**
   * File input element for uploads.
   */
  fileInput: 'input[type="file"]',

  /**
   * Real-time X data toggle (usually on by default).
   */
  realtimeDataToggle: '[data-testid="realtime-data-toggle"]',
};

/**
 * Voice mode controls (the browser voice-dialogue backend, voice/).
 *
 * The start control is `grokFeatureSelectors.voiceModeButton`, observed by the
 * adapter's earlier UI survey (adapters/docs/Grok.status.md) but never driven:
 * whether it starts a spoken conversation on grok.com (rather than on the
 * mobile apps only) is UNVERIFIED, as is the stop control. A live probe must
 * confirm them before a benchmark run.
 */
export const grokVoiceModeSelectors = {
  /** Candidates for the button that starts voice mode, tried in order. */
  start: [grokFeatureSelectors.voiceModeButton, 'button[aria-label*="voice mode" i]'],
  /** Candidates for the control that ends it. */
  stop: ['button[aria-label="Exit voice mode"]', 'button[aria-label="End voice mode"]'],
};
