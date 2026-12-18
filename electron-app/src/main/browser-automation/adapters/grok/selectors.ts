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
 * @see ../docs/Grok.design.md for the historical design.
 * @see milestones/2026-11-19-Cloud-Sessions.milestones.org (LEGACY-M10) for current milestones.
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
  // 2026-12-02: the composer is `div.tiptap.ProseMirror[role="textbox"]`
  // labelled "Message Grok" (it was "Ask Grok anything").
  input: selector('div[role="textbox"][aria-label="Message Grok"]')
    .withFallback('div[role="textbox"][aria-label="Ask Grok anything"]')
    .withFallback('div[role="combobox"][aria-label="Ask Grok anything"]')
    .withFallback('[contenteditable="true"]')
    .withFallback('[data-testid="prompt-textarea"]')
    .withDescription('Main prompt input (contenteditable)'),

  /**
   * Send message button.
   * Appears when text is entered in the input.
   */
  // 2026-12-02: `button[type="submit"][aria-label="Send"]`.
  submit: selector('button[aria-label="Send"]')
    .withFallback('button[aria-label="Submit"]')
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
 * VERIFIED on a signed-in grok.com on 2026-11-03 (VMP-M7; the managed
 * profile `ah ask` uses, headless Chromium 1228): the composer's "Enter voice
 * mode (⌘⇧O)" button starts a spoken conversation in the page, which opens
 * the microphone, plays a short chime, answers aloud through Web Audio and
 * shows both sides as `[data-message-role]` messages; "Exit voice mode" ends
 * it. While voice is on, the composer ("Ask Grok anything") is replaced by a
 * text box labelled "How can Grok help?" (`composer`). The adapter's older
 * `voiceModeButton` (the exact label without the shortcut) no longer matches
 * and is kept only as a fallback.
 */
export const grokVoiceModeSelectors = {
  /** Candidates for the button that starts voice mode, tried in order. */
  start: [
    // Observed 2026-11-15 (headless): the composer's icon button,
    // aria-label="Voice mode" (no shortcut in the label; aria-keyshortcuts
    // "Meta+Shift+O") with data-composer-action="voice". The label is matched
    // exactly, so "Exit voice mode" never matches.
    'button[data-composer-action="voice"]',
    'button[aria-label="Voice mode" i]',
    // Observed 2026-11-03: the label carries the shortcut, "Enter voice mode (⌘⇧O)".
    'button[aria-label^="Enter voice mode"]',
    grokFeatureSelectors.voiceModeButton,
    // Not *="voice mode": that also matches the "Exit voice mode" button.
    'button[aria-label*="enter voice mode" i]',
  ],
  /** Candidates for the control that ends it. */
  stop: ['button[aria-label="Exit voice mode"]', 'button[aria-label="End voice mode"]'],
  /**
   * Overlays observed on grok.com 2026-11-03 that cover the composer: the
   * cookie notice (its "Reject All", which keeps optional cookies off) and the
   * feature-email prompt ("No, thank you").
   */
  dismiss: ['button:has-text("Reject All")', 'button:has-text("No, thank you")'],
  /**
   * The text box voice mode shows in place of the composer (observed
   * 2026-11-03; the composer "Ask Grok anything" is hidden while voice is on).
   */
  composer: [
    // Observed 2026-11-15: while voice is on, the text box is a
    // textarea labelled "Ask, create images, or build anything…" (the composer
    // "Message Grok", a contenteditable, is replaced).
    'textarea[aria-label^="Ask, create images"]',
    'textarea[aria-label="How can Grok help?"]',
  ],
};

/**
 * Grok's answer body inside an assistant turn. 2026-12-02:
 * `[data-testid="assistant-message"] [data-response-markdown="true"]`
 * (a `role="article"` turn whose `<h2>Grok</h2>` heading and
 * `[data-testid="response-footer-actions"]` toolbar are not part of the
 * answer); before that, `.response-content-markdown` inside a
 * `.message-bubble`.
 */
export const GROK_ANSWER_BODY_SELECTOR =
  '[data-testid="assistant-message"] [data-response-markdown], ' +
  '[data-testid="assistant-message"] .response-content-markdown, ' +
  '.message-bubble:not(.bg-surface-user-bubble) .response-content-markdown';

/**
 * Composer model menu (2026-12-02): `button[aria-label^="Model:"]` ("Model:
 * Auto") opens a menu of `menuitemcheckbox` rows Auto · Fast · Expert ·
 * Heavy · Build. There is no Think or DeepSearch toggle any more.
 */
export const grokModelMenuSelectors = {
  button: 'button[aria-label^="Model:"]',
  row: '[role="menu"] [role="menuitemcheckbox"], [role="menu"] [role="menuitemradio"]',
};
