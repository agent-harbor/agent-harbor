// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// The feedback iframe postMessage contract lives in webui-shared so the WebUI
// and the editor extensions run one implementation of it
// (specs/Agent-Feedback.md § "Iframe rendering and the postMessage protocol").
// Do not add logic here: a fork would let the two renderers drift.
export * from '@agent-harbor/webui-shared/lib/feedback-postmessage';
