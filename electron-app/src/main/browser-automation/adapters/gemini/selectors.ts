/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Google Gemini-specific DOM selectors for browser automation.
 * These selectors target the Gemini web interface elements using
 * data-testid attributes where available, with fallbacks for stability.
 *
 * Key differences from ChatGPT/Claude:
 * - Input is contenteditable with aria-label "Enter a prompt here"
 * - Quality modes instead of model selection (Fast/Quality/Creative)
 * - Deep Research with multi-step plan UI
 * - Gems for custom personas/assistants
 * - Google Workspace integration (Gmail, Drive, Calendar, Docs)
 * - Google Account authentication instead of service-specific auth
 *
 * @see ../docs/Gemini.design.md for the historical design.
 * @see milestones/2026-11-19-Cloud-Sessions.milestones.org (LEGACY-M10) for current milestones.
 */

import { selector } from '../selector.js';
import { SUPPORTED_CHROMIUM_MAJOR_RANGE } from '../runtime.js';

/**
 * Core selectors for Gemini chat interface.
 * These target the main input, buttons, and message containers.
 */
export const geminiSelectors = {
  /**
   * Main prompt input.
   * Gemini uses a contenteditable div with aria-label for the input field.
   */
  input: selector('div.ql-editor[contenteditable="true"]')
    .withFallback('div[role="textbox"][aria-label="Enter a prompt for Gemini"]')
    .withFallback('[contenteditable="true"]')
    .withObservation({
      observedAt: '2026-07-03',
      browserMajorRange: SUPPORTED_CHROMIUM_MAJOR_RANGE,
      notes: 'Current Gemini composer variants (Quill/editor textbox fallback)',
    })
    .withDescription('Main prompt input (Quill contenteditable)'),

  /**
   * Send message button.
   * Appears when text is entered in the input.
   */
  submit: selector('button[aria-label="Send message"]')
    .withFallback('button.send-button')
    .withFallback('[data-testid="send-button"]')
    .withObservation({
      observedAt: '2026-07-03',
      browserMajorRange: SUPPORTED_CHROMIUM_MAJOR_RANGE,
      notes: 'Current Gemini send-button variants',
    })
    .withDescription('Send message button'),

  /**
   * Stop generation button.
   * Visible only during response streaming.
   */
  stop: selector('button[aria-label="Stop response"]')
    .withFallback('button[aria-label="Stop"]')
    .withFallback('button.stop')
    .withFallback('[data-testid="stop-button"]')
    .withDescription('Stop generation button'),

  /**
   * Assistant message container.
   * Contains the response content from Gemini (custom `<model-response>`
   * element in the current UI, with the rendered markdown inside
   * `.markdown-main-panel`).
   */
  responseContainer: selector('model-response')
    .withFallback('.model-response')
    .withFallback('.markdown-main-panel')
    // Legacy/alternate UI incarnation (kept as a fallback so the adapter tolerates
    // UI variance across Gemini versions).
    .withFallback('[data-message-role="model"]')
    .withObservation({
      observedAt: '2026-07-03',
      browserMajorRange: SUPPORTED_CHROMIUM_MAJOR_RANGE,
      notes: 'Current Gemini response containers plus legacy model-message fallback',
    })
    .withDescription('Model response container'),

  /**
   * User message element.
   * Contains messages sent by the user.
   */
  userMessage: selector('[data-message-role="user"]')
    .withFallback('[data-testid="user-message"]')
    .withDescription('User message'),

  /**
   * Assistant/model message element.
   * Contains responses from Gemini.
   */
  assistantMessage: selector('[data-message-role="model"]')
    .withFallback('[data-testid="model-message"]')
    .withDescription('Model message'),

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
 * Authentication-related selectors for Gemini.
 * Uses Google Account authentication indicators.
 */
export const geminiAuthSelectors = {
  /**
   * Selectors that indicate the user is logged in.
   *
   * Only the fallback for frames that cannot evaluate scripts: on a real
   * page `verifyLogin` classifies it in-page with `classifyGeminiLoginPage`
   * (./login-check.ts), which requires the account control to name the
   * account and no sign-in control to be present.
   */
  loggedIn: [
    // The account switcher carries an aria-label like
    // "Google Account: Alex Example (alex.example@example.test)". In the current
    // UI this lives on an <a>, not a <button>, so match any element.
    '[aria-label*="Google Account"]',
    'img[alt*="Google Account"]',
    // NOTE: [data-ogsr-up] was removed — it exists on Google pages regardless
    // of authentication state and caused false-positive auth detection.
    '[data-testid="user-menu"]',
  ],

  /**
   * Selectors that indicate the user is NOT logged in.
   * Presence of any of these indicates unauthenticated state.
   */
  loggedOut: [
    'a[href*="ServiceLogin"]',
    'button:has-text("Sign in")',
    '[data-testid="sign-in-button"]',
    '[data-test-id="sign-in-button"]',
  ],

  /**
   * URL for the settings page.
   */
  settingsUrl: 'https://gemini.google.com/settings',
};

/**
 * Chat history sidebar selectors for Gemini.
 * Used to navigate and manage conversation history.
 */
export const geminiHistorySelectors = {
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
   * Gemini uses /app/{id} URLs.
   */
  chatItem: selector('[data-testid="conversation-item"]')
    .withFallback('a[href^="/app/"]')
    .withDescription('Individual chat item in sidebar'),

  /**
   * New chat button.
   * Creates a fresh conversation.
   */
  newChat: selector('[data-testid="new-chat-button"]')
    .withFallback('a[href="/app"]')
    .withFallback('button:has-text("New chat")')
    .withDescription('New chat button'),
};

/**
 * Quality mode selectors for Gemini.
 * Gemini uses Fast/Quality/Creative modes instead of model selection.
 */
export const geminiModeSelectors = {
  /**
   * Mode picker button (shows current model, e.g. "Pro"). Opens a FLAT menu whose
   * rows are the models (3.x Flash-Lite / Flash / Pro) AND the thinking modes
   * ("Extended thinking", "Deep Think") as siblings — there is no longer a nested
   * "Thinking level" submenu (the pre-2026-07 UI had one; the adapter now clicks the
   * Deep Think / Extended row directly).
   */
  // Comma-joined so a single querySelector matches the current UI or a legacy/alternate
  // incarnation (the trailing `[data-testid="mode-selector"]` covers the older
  // quality-mode picker still used by getQualityMode/setQualityMode).
  modeButton:
    '[data-test-id="bard-mode-menu-button"], button.gds-mode-switch-button, [data-testid="mode-selector"]',

  /**
   * Fallback mode picker button (class-based).
   */
  modeButtonFallback: 'button.gds-mode-switch-button',

  /**
   * Mode-menu rows are `<gem-menu-item role="menuitem">`. Both the model rows and the
   * thinking-mode rows ("Extended thinking Complex problem solving", "Deep Think Max
   * parallel reasoning") match this; `selectThinkingLevel` picks the target row by
   * text-prefix in code (e.g. "Deep Think", "Extended") since rows have no stable id.
   */
  menuItemRole: 'gem-menu-item[role="menuitem"], [role="menuitem"], [role="menuitemradio"]',
};

/**
 * Deep Research selectors for Gemini.
 * Deep Research is a multi-step comprehensive research feature.
 */
export const geminiResearchSelectors = {
  /**
   * Deep Research toggle button.
   */
  toggle: 'button[aria-label="Deep Research"]',

  /**
   * Research plan container showing the steps.
   */
  planContainer: '[data-testid="research-plan"]',

  /**
   * Individual research step element.
   */
  step: '[data-testid="research-step"]',

  /**
   * Thinking/progress panel during research.
   */
  thinkingPanel: '[data-testid="thinking-panel"]',

  /**
   * Research sources list.
   */
  sourcesList: '[data-testid="research-sources"]',

  /**
   * Individual source item.
   */
  sourceItem: '[data-testid="research-source"]',
};

/**
 * Gems selectors for Gemini.
 * Gems are custom personas/assistants.
 */
export const geminiGemsSelectors = {
  /**
   * Gems button to open the Gems panel.
   */
  button: 'button[aria-label="Gems"]',

  /**
   * Gems list container.
   */
  list: '[data-testid="gem-list"]',

  /**
   * Individual gem item.
   */
  item: '[data-testid="gem-item"]',

  /**
   * Create new gem button.
   */
  createButton: '[data-testid="create-gem-button"]',
};

/**
 * Workspace integration selectors for Gemini.
 * Google Workspace services (Gmail, Drive, Calendar, Docs).
 */
export const geminiWorkspaceSelectors = {
  /**
   * Workspace settings button.
   */
  settingsButton: '[data-testid="workspace-settings"]',

  /**
   * Gmail integration toggle.
   */
  gmailToggle: '[data-testid="workspace-gmail"]',

  /**
   * Drive integration toggle.
   */
  driveToggle: '[data-testid="workspace-drive"]',

  /**
   * Calendar integration toggle.
   */
  calendarToggle: '[data-testid="workspace-calendar"]',

  /**
   * Docs integration toggle.
   */
  docsToggle: '[data-testid="workspace-docs"]',

  /**
   * Workspace services list.
   */
  servicesList: '[data-testid="workspace-services"]',
};

/**
 * Feature toggle and file selectors for Gemini.
 */
export const geminiFeatureSelectors = {
  /**
   * File upload button.
   */
  uploadButton: 'button[aria-label="Open upload file menu"]',

  /**
   * Microphone/voice input button.
   */
  microphoneButton: 'button[aria-label="Microphone"]',

  /**
   * File input element for uploads.
   */
  fileInput: 'input[type="file"]',

  /**
   * Image/camera button.
   */
  cameraButton: 'button[aria-label="Camera"]',

  /**
   * Canvas button (collaborative canvas feature).
   */
  canvasButton: '[data-testid="canvas-button"]',

  /**
   * Code execution toggle.
   */
  codeExecutionToggle: '[data-testid="code-execution-toggle"]',
};

/**
 * Export/settings selectors for Gemini.
 */
export const geminiSettingsSelectors = {
  /**
   * Settings button.
   */
  settingsButton: '[data-testid="settings-button"]',

  /**
   * Activity settings page indicator.
   */
  activitySettings: '[data-testid="activity-settings"]',

  /**
   * Share conversation button.
   */
  shareButton: 'button:has-text("Share")',
};

/**
 * Gemini Live controls (the browser voice-dialogue backend, voice/).
 *
 * UNVERIFIED, and possibly absent from the web app: Google's help article
 * "Go Live with Gemini in Chrome" (https://support.google.com/gemini/answer/16363185)
 * starts Live on a computer from Chrome's own "Ask Gemini" control at the
 * top of the browser, which is browser UI that page automation cannot click,
 * not from gemini.google.com. These candidates are for a Live control in the
 * web app itself, if the operator's account has one; `microphoneButton` above
 * is dictation (speech to text in the prompt box), not Live. A live probe
 * must confirm them before a benchmark run.
 *
 * Still unverified on 2026-11-03 (VMP-M7): the operator's managed profile was
 * not signed in to Google in the voice browser (gemini.google.com redirected
 * to accounts.google.com's account chooser, headless and headed), so whether
 * the web app offers Live to this account could not be seen.
 */
export const geminiVoiceModeSelectors = {
  /** Candidates for the button that starts Gemini Live, tried in order. */
  start: [
    'button[aria-label="Start Gemini Live"]',
    'button[aria-label="Gemini Live"]',
    'button[aria-label*="Live" i]',
  ],
  /** Candidates for the control that ends Live. */
  stop: ['button[aria-label="End Live"]', 'button[aria-label="End"]', 'button:has-text("End")'],
};
