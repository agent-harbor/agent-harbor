/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * ChatGPT-specific DOM selectors for browser automation.
 * These selectors target the ChatGPT web interface elements using
 * data-testid attributes where available, with fallbacks for stability.
 *
 * @see ../docs/ChatGPT.design.md for the historical design.
 * @see milestones/2026-11-19-Cloud-Sessions.milestones.org (LEGACY-M10) for current milestones.
 */

import { selector } from '../selector.js';
import { SUPPORTED_CHROMIUM_MAJOR_RANGE } from '../runtime.js';

/**
 * Core selectors for ChatGPT chat interface.
 * These target the main input, buttons, and message containers.
 */
export const chatGptSelectors = {
  /**
   * Main prompt input textarea.
   * ChatGPT uses a data-testid for the primary input.
   */
  input: selector('[role="textbox"][aria-label*="Chat with ChatGPT"]')
    .withFallback('[data-testid="prompt-textarea"]')
    .withFallback('#prompt-textarea')
    .withFallback('[role="textbox"][aria-label*="Ask"]')
    .withFallback('textarea[placeholder*="Ask anything"]')
    .withFallback('textarea[placeholder*="Message"]')
    .withFallback('[contenteditable="true"][role="textbox"]')
    .withObservation({
      observedAt: '2026-07-03',
      browserMajorRange: SUPPORTED_CHROMIUM_MAJOR_RANGE,
      notes: 'Current ChatGPT composer variants in the supported Electron/Chromium range',
    })
    .withDescription('Main prompt input textarea'),

  /**
   * Send message button.
   * Appears when text is entered in the input.
   */
  submit: selector('[data-testid="send-button"]')
    .withFallback('button[aria-label="Send"]')
    .withFallback('button[aria-label*="Send"]')
    .withFallback('button[data-testid="send-button"]')
    .withFallback('form button[type="submit"]')
    .withFallback('button[type="submit"]')
    .withObservation({
      observedAt: '2026-07-03',
      browserMajorRange: SUPPORTED_CHROMIUM_MAJOR_RANGE,
      notes: 'Current ChatGPT send-button variants after composer-menu UI drift',
    })
    .withDescription('Send message button'),

  /**
   * Stop generation button.
   * Visible only during response streaming.
   */
  stop: selector('[data-testid="stop-button"]')
    .withFallback('button[aria-label="Stop"]')
    .withFallback('button:has-text("Stop")')
    .withDescription('Stop generation button'),

  /**
   * Assistant message container.
   * Contains the response content from ChatGPT.
   */
  responseContainer: selector('[data-message-author-role="assistant"]')
    .withFallback('.agent-turn')
    .withObservation({
      observedAt: '2026-07-03',
      browserMajorRange: SUPPORTED_CHROMIUM_MAJOR_RANGE,
      notes: 'Current ChatGPT assistant response containers',
    })
    .withDescription('Assistant message container'),

  /**
   * User message element.
   * Contains messages sent by the user.
   */
  userMessage: selector('[data-message-author-role="user"]').withDescription('User message'),

  /**
   * Assistant message element.
   * Contains responses from the AI assistant.
   */
  assistantMessage: selector('[data-message-author-role="assistant"]').withDescription(
    'Assistant message',
  ),

  /**
   * System message element.
   * Contains system-level messages (rare in ChatGPT UI).
   */
  systemMessage: selector('[data-message-author-role="system"]').withDescription('System message'),

  /**
   * Streaming indicator.
   * The stop button's visibility indicates active streaming.
   */
  streamingIndicator: selector('[data-testid="stop-button"]').withDescription(
    'Stop button visible = streaming',
  ),
};

/**
 * Authentication-related selectors for ChatGPT.
 * Used to detect login state and user profile information.
 */
export const chatGptAuthSelectors = {
  /**
   * Selectors that indicate the user is logged in.
   * Presence of any of these indicates authenticated state.
   */
  loggedIn: [
    'nav[aria-label="Chat history"]',
    'a[href="/deep-research"]',
    '[data-testid="profile-button"]',
    '[data-testid="accounts-profile-button"]',
    'img[alt*="User"]',
    'button[aria-label="Open profile menu"]',
    '[role="button"][aria-label="Open profile menu"]',
    'button[aria-label*="profile"]',
  ],

  /**
   * Selectors that indicate the user is NOT logged in.
   * Presence of any of these indicates unauthenticated state.
   */
  loggedOut: [
    '[data-testid="login-button"]',
    'a[href*="auth"]',
    'button:has-text("Log in")',
    'button:has-text("Sign up")',
  ],

  /**
   * URL for the settings/profile page.
   * Used for login verification.
   */
  profileUrl: 'https://chatgpt.com/settings',

  /**
   * Indicator that the settings page has loaded.
   */
  profileIndicator: '[data-testid="settings-page"]',
};

/**
 * Chat history sidebar selectors for ChatGPT.
 * Used to navigate and manage conversation history.
 */
export const chatGptHistorySelectors = {
  /**
   * The chat history sidebar container.
   */
  sidebar: selector('nav[aria-label="Chat history"]')
    .withFallback('.conversation-list')
    .withFallback('[data-testid="chat-history"]')
    .withDescription('Chat history sidebar'),

  /**
   * Individual chat item in the sidebar.
   * Each represents a conversation.
   */
  chatItem: selector('a[href^="/c/"]')
    .withFallback('[data-testid="conversation-item"]')
    .withDescription('Individual chat item in sidebar'),

  /**
   * New chat button.
   * Creates a fresh conversation.
   */
  newChat: selector('[data-testid="new-chat-button"]')
    .withFallback('a[href="/"]')
    .withDescription('New chat button'),
};

/**
 * Feature toggle and model selection selectors for ChatGPT.
 * Used to enable/disable features and select AI models.
 */
export const chatGptFeatureSelectors = {
  /**
   * Composer plus button.
   * Opens the Radix tools/features menu from the composer.
   */
  composerPlusButton: '[data-testid="composer-plus-btn"]',

  /**
   * Model selector dropdown button.
   * Opens the model selection menu.
   */
  modelSelectorButton: '[data-testid="model-switcher-dropdown-button"]',

  /**
   * Prefix for model option elements.
   * Full selector is this prefix + model ID.
   */
  modelOptionPrefix: '[data-testid="model-option-"]',

  /**
   * Web search toggle button.
   * Enables/disables web search for responses.
   */
  searchToggle: 'button:has-text("Search")',

  /**
   * Deep research menu item in the composer tools menu.
   * ChatGPT exposes this as a Radix menu item radio entry.
   */
  researchToggle: '[role="menuitemradio"]:has-text("Deep research")',

  /**
   * Sidebar entrypoint for the dedicated deep research page.
   */
  researchSidebarLink: 'a[href="/deep-research"]',

  /**
   * Agent mode toggle button.
   * Enables autonomous task execution.
   */
  agentToggle: 'button:has-text("Agent")',

  /**
   * Canvas feature button.
   * Opens the collaborative editing canvas.
   */
  canvasButton: 'button:has-text("Canvas")',

  /**
   * File attachment button.
   * Opens file upload dialog.
   */
  attachButton: 'button[aria-label="Attach"]',

  /**
   * File input element for uploads.
   * Hidden input triggered by attach button.
   */
  fileInput: 'input[type="file"]',
};

/**
 * Voice mode controls (the browser voice-dialogue backend, voice/).
 *
 * The first candidates were written before any observation, from OpenAI's
 * help article "Voice Mode FAQ" (https://help.openai.com/articles/8400625),
 * which starts a voice conversation on chatgpt.com from the Voice icon on the
 * right side of the prompt window and shows its transcript in the chat
 * (unless "Separate mode" is on), and the composer's data-testid naming the
 * adapter already relies on. A live probe
 * (voice/web-voice-session.ts `probeVoiceMode`) must confirm them before a
 * benchmark run; the first logged-in run records what the page really has
 * (2026-11-17, below).
 *
 * Still unverified on 2026-11-03 (VMP-M7): the operator's managed profile was
 * not signed in to chatgpt.com in the voice browser (headless: a Cloudflare
 * challenge page; headed: redirected to /auth/login), so the page with the
 * Voice icon was never reached.
 *
 * Observed 2026-11-17 on a signed-in chatgpt.com (VMP-M7; the
 * installed Google Chrome 157 in the voice backend's `end-user` posture, a
 * copy of the managed profile `default`): the composer shows a "Dictate"
 * button and a "Start Voice" button. "Start Voice" opens voice mode in a new
 * conversation (the fake microphone opens and the reply is audible); voice
 * mode then shows "Turn off microphone", "Voice settings" and "End Voice", and
 * a text box labelled "Type" (a contenteditable `div[role="textbox"]`) in
 * place of the composer "Ask ChatGPT". None of the help-article candidates
 * below matched; they stay as fallbacks.
 */
export const chatGptVoiceModeSelectors = {
  /** Candidates for the composer's "start voice mode" button, tried in order. */
  start: [
    // Observed 2026-11-17. Exact label: "Dictate" (speech-to-text into the
    // composer, not voice mode) never matches.
    'button[aria-label="Start Voice"]',
    'button[data-testid="composer-speech-button"]',
    'button[aria-label="Start voice mode"]',
  ],
  /** Candidates for the control that ends voice mode. */
  stop: [
    // Observed 2026-11-17.
    'button[aria-label="End Voice"]',
    'button[aria-label="End voice mode"]',
    'button[aria-label="End"]',
  ],
  /**
   * The text box voice mode shows in place of the composer "Ask ChatGPT"
   * (observed 2026-11-17: labelled "Type", a contenteditable
   * `div[role="textbox"]`). The page keeps a hidden twin of it ahead of the
   * shown one (0x0, both during and after the spoken reply), so it is matched
   * by visibility, never by position (voice/web-voice-session.ts
   * `visibleMatch`); the first side-channel check missed it for that reason.
   * Verified for the side channel on 2026-11-17 (the second check):
   * typed into during voice mode, voice mode stayed on and the question was
   * answered aloud.
   */
  composer: ['[role="textbox"][aria-label="Type"]'],
};
