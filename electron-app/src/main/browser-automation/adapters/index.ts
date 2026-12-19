/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Chat Service Adapter System - Main Entry Point
 *
 * This module provides a unified interface for automating chat-based AI services
 * (ChatGPT, Claude, Gemini, Grok) through browser automation with Playwright.
 *
 * Architecture:
 * - types.ts: Shared data types for messages, responses, and streaming events
 * - errors.ts: Structured error handling with typed error codes
 * - selector.ts: DOM element targeting with fallback support
 * - base-adapter.ts: Abstract base class for service-specific adapters
 *
 * Usage:
 * ```typescript
 * import {
 *   ChatServiceAdapter,
 *   ChatFeature,
 *   ChatStreamEvent,
 *   selector,
 * } from './adapters';
 *
 * // Implement a service-specific adapter
 * class MyChatAdapter extends ChatServiceAdapter {
 *   // ... implementation
 * }
 * ```
 *
 * @see docs/ChatServiceAdapter.design.md for the historical design.
 * @see milestones/2026-11-19-Cloud-Sessions.milestones.org (LEGACY-M10) for current milestones.
 */

// Re-export all types from types.ts
export {
  // Enums
  ChatFeature,
  MessageRole,

  // Core interfaces
  type ModelInfo,
  type ModelInfoJson,
  type TierInfo,
  type RateLimits,
  type UsageModelBreakdown,
  type UsageRecord,
  type ChatCapabilities,
  type ChatMessage,
  type ChatMessageJson,
  type SubmitOptions,
  type ChatResponse,
  type TokenUsage,
  type Citation,
  type ArtifactType,
  type ArtifactInfo,
  type ResearchStep,
  type ResearchStepStatus,
  type DeepResearchOptions,

  // Streaming event types
  type ChatStreamEvent,
  type ChatStreamEventType,
  type ChatStreamEventJson,
  type StreamStartedEvent,
  type StreamCompletedEvent,
  type StreamFailedEvent,
  type ThinkingDeltaEvent,
  type ThinkingCompleteEvent,
  type ResearchPlanCreatedEvent,
  type ResearchStepUpdateEvent,
  type ResearchSourceEvent,
  type TextDeltaEvent,
  type CodeBlockStartEvent,
  type CodeDeltaEvent,
  type CodeBlockEndEvent,
  type ToolCallStartEvent,
  type ToolCallEndEvent,
  type ArtifactStartEvent,
  type ArtifactDeltaEvent,
  type ArtifactEndEvent,
  type ImageGenerationStartEvent,
  type ImageGeneratedEvent,
  type CitationEvent,

  // History types
  type ListChatsOptions,
  type ChatSummary,
  type ChatSummaryJson,
  type ExportFormat,
  type ExportedChat,
  type ShareOptions,
  type ShareResult,
  type LoginStatus,

  // Conversion functions
  modelInfoToJson,
  modelInfoFromJson,
  chatMessageToJson,
  chatMessageFromJson,
  usageRecordToJson,
  chatStreamEventToJson,
  chatStreamEventFromJson,
  chatSummaryToJson,
  chatSummaryFromJson,
} from './types.js';

// Re-export error types and class from errors.ts
export { type ChatErrorCode, ChatError } from './errors.js';

// Re-export selector types and utilities from selector.ts
export {
  type Selector,
  type SelectorObservation,
  type WaitOptions,
  SelectorBuilder,
  selector,
  testId,
  ariaLabel,
  role,
  fromSelector,
} from './selector.js';

// Re-export runtime-awareness utilities
export {
  type BrowserVersion,
  type BrowserMajorRange,
  type AutomationBrowserRuntime,
  type ProcessVersionsSnapshot,
  SUPPORTED_CHROMIUM_MAJOR_RANGE,
  formatBrowserMajorRange,
  parseBrowserVersion,
  detectAutomationBrowserRuntime,
  isSupportedAutomationBrowserRuntime,
  buildUnsupportedBrowserVersionMessage,
} from './runtime.js';

// Re-export base adapter and related types from base-adapter.ts
export {
  type ChatInterface,
  type ChatHistoryProvider,
  ChatSession,
  ChatServiceAdapter,
} from './base-adapter.js';

// Re-export ChatGPT adapter and selectors
export {
  ChatGptAdapter,
  chatGptSelectors,
  chatGptAuthSelectors,
  chatGptHistorySelectors,
  chatGptFeatureSelectors,
} from './chatgpt/index.js';

// Re-export Claude adapter and selectors
export {
  ClaudeAdapter,
  claudeSelectors,
  claudeAuthSelectors,
  claudeHistorySelectors,
  claudeThinkingSelectors,
  claudeArtifactSelectors,
  claudeFeatureSelectors,
  claudeExportSelectors,
  type ProjectInfo,
  type McpServerInfo,
  type ClaudeService,
  getClaudeUsageInfo,
  parseClaudeUsageMeters,
} from './claude/index.js';

// Re-export Gemini adapter and selectors
export {
  GeminiAdapter,
  geminiSelectors,
  geminiAuthSelectors,
  geminiHistorySelectors,
  geminiModeSelectors,
  geminiResearchSelectors,
  geminiGemsSelectors,
  geminiWorkspaceSelectors,
  geminiFeatureSelectors,
  type GeminiMode,
  type GoogleService,
  type GemInfo,
  type GeminiResearchOptions,
  type GeminiService,
} from './gemini/index.js';

// Re-export Grok adapter and selectors
export {
  GrokAdapter,
  grokSelectors,
  grokAuthSelectors,
  grokHistorySelectors,
  grokModelSelectors,
  grokThinkingSelectors,
  grokDeepsearchSelectors,
  grokImagineSelectors,
  grokFeatureSelectors,
  type GrokImageOptions,
  type GeneratedImage,
  type GrokService,
} from './grok/index.js';
